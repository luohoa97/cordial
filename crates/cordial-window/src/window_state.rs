//! What state a window was left in, kept per profile (ADR-013, so a fullscreen
//! choice on a throwaway profile does not follow the user): `window.json` for the
//! launcher and `game-window.json` for the one Roblox runs in.
//!
//! The size is the *unmaximised* one, and nothing writes it while maximised or
//! fullscreen, because a transition in flight reports their extent through the
//! same properties. There is no position: Wayland cannot place a toplevel
//! (ADR-011).
//!
//! Both windows restore before they are shown, with their F11 handlers installed
//! before the first frame, so a restored fullscreen window with a broken renderer
//! still has a way out.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// One profile's remembered window state. `#[serde(default)]` lets a file written
/// before a field existed still load.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct WindowState {
    pub fullscreen: bool,
    /// Separate from fullscreen: leaving fullscreen on a window that was maximised
    /// must put it back to maximised, not to its floating size.
    pub maximised: bool,
    /// The windowed size to restore, kept even while fullscreen because leaving it
    /// needs one. `None` uses the window's built-in default.
    pub width: Option<i32>,
    pub height: Option<i32>,
}

impl WindowState {
    /// Discard a saved size no real window had. `fit_within` clamps a requested size
    /// with `min`, which a negative value would slip straight past.
    fn sanitised(self) -> Self {
        const MAX_SIDE: i32 = 16384; // Comfortably past any real display; a
                                     // floor against nonsense, not a policy.
        Self {
            fullscreen: self.fullscreen,
            maximised: self.maximised,
            width: self.width.filter(|w| (1..=MAX_SIDE).contains(w)),
            height: self.height.filter(|h| (1..=MAX_SIDE).contains(h)),
        }
    }
}

/// Which window a record is about. An enum so a caller cannot invent a third
/// file name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Which {
    /// The launcher: the profile menu, Play and Join.
    Launcher,
    /// The window Roblox itself draws into (`android::wayland`).
    Game,
}

impl Which {
    fn file(self) -> &'static str {
        match self {
            Which::Launcher => "window.json",
            Which::Game => "game-window.json",
        }
    }
}

/// This profile's window-state file for `which`. `CORDIAL_WINDOW_STATE` overrides
/// it as a development switch, for the launcher only: one path for both windows
/// would make the game window silently inherit the launcher's geometry.
pub fn path_in(profile_dir: &Path, which: Which) -> PathBuf {
    if which == Which::Launcher {
        if let Some(override_path) = std::env::var_os("CORDIAL_WINDOW_STATE") {
            return PathBuf::from(override_path);
        }
    }
    profile_dir.join(which.file())
}

/// Read a profile's window state. A missing or malformed file (likely an
/// interrupted write) gives the default rather than refusing to start.
pub fn load(profile_dir: &Path, which: Which) -> WindowState {
    let path = path_in(profile_dir, which);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return WindowState::default();
    };
    match serde_json::from_str::<WindowState>(&text) {
        Ok(state) => state.sanitised(),
        Err(e) => {
            tracing::warn!(
                target: "window",
                "{} is not usable ({e}); starting windowed at the default size",
                path.display()
            );
            WindowState::default()
        }
    }
}

/// Save a profile's window state. It must not take `profile::acquire`'s lock:
/// that refuses while a client runs on the profile, and a fullscreen toggle in
/// the launcher has to work regardless.
pub fn save(profile_dir: &Path, which: Which, state: &WindowState) -> std::io::Result<()> {
    std::fs::create_dir_all(profile_dir)?;
    let text = serde_json::to_string_pretty(state).expect("WindowState always serialises");
    std::fs::write(path_in(profile_dir, which), text)
}

/// Restore `state` onto `window` before it is shown and keep the file up to date.
/// The directory is taken once, unlike in `window.rs`, where the selected profile
/// can change while the launcher is open.
pub fn remember(window: &gtk4::Window, profile_dir: PathBuf, which: Which) {
    use libadwaita::glib;
    use libadwaita::prelude::*;

    let state = load(&profile_dir, which);
    if let (Some(w), Some(h)) = (state.width, state.height) {
        window.set_default_size(w, h);
    }
    // Before the window is presented, so it maps maximised rather than being
    // seen at its floating size for a frame and then snapping.
    if state.maximised {
        window.maximize();
    }
    if state.fullscreen {
        window.fullscreen();
    }

    let write = {
        let dir = profile_dir.clone();
        move |f: &dyn Fn(&mut WindowState)| {
            let mut state = load(&dir, which);
            f(&mut state);
            if let Err(e) = save(&dir, which, &state) {
                tracing::warn!(target: "window", "could not save {} state: {e}", path_in(&dir, which).display());
            }
        }
    };

    {
        let write = write.clone();
        window.connect_maximized_notify(move |w| {
            let on = w.is_maximized();
            write(&move |s| s.maximised = on);
        });
    }
    {
        let write = write.clone();
        window.connect_fullscreened_notify(move |w| {
            let on = w.is_fullscreen();
            write(&move |s| s.fullscreen = on);
        });
    }

    // Size is debounced as in `window.rs`: GTK fires these on every step of a
    // drag.
    let pending: std::rc::Rc<std::cell::Cell<Option<glib::SourceId>>> = std::rc::Rc::new(std::cell::Cell::new(None));
    let schedule = {
        let window = window.clone();
        let pending = pending.clone();
        let write = write.clone();
        move || {
            if let Some(id) = pending.take() {
                id.remove();
            }
            let window = window.clone();
            let write = write.clone();
            let pending_inner = pending.clone();
            let id = glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
                pending_inner.set(None);
                // The unmaximised size is the one worth keeping; both of these
                // states report their own extent through the same properties
                // while a transition is in flight.
                if window.is_fullscreen() || window.is_maximized() {
                    return;
                }
                let (w, h) = (window.default_width(), window.default_height());
                write(&move |s| {
                    s.width = Some(w);
                    s.height = Some(h);
                });
            });
            pending.set(Some(id));
        }
    };
    {
        let schedule = schedule.clone();
        window.connect_default_width_notify(move |_| schedule());
    }
    {
        let schedule = schedule.clone();
        window.connect_default_height_notify(move |_| schedule());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("cordial-window-state-test-{tag}"));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn a_profile_with_no_file_starts_windowed_at_no_saved_size() {
        let dir = scratch("absent");
        let state = load(&dir, Which::Launcher);
        assert!(!state.fullscreen);
        assert_eq!(state.width, None);
        assert_eq!(state.height, None);
    }

    #[test]
    fn a_malformed_file_falls_back_to_windowed_rather_than_refusing_to_start() {
        let dir = scratch("malformed");
        std::fs::write(path_in(&dir, Which::Launcher), "{not json").unwrap();
        assert!(!load(&dir, Which::Launcher).fullscreen);
    }

    #[test]
    fn a_saved_fullscreen_choice_round_trips() {
        let dir = scratch("fullscreen-roundtrip");
        save(&dir, Which::Launcher, &WindowState { fullscreen: true, maximised: false, width: None, height: None })
            .unwrap();
        assert!(load(&dir, Which::Launcher).fullscreen);
    }

    #[test]
    fn a_saved_size_round_trips() {
        let dir = scratch("size-roundtrip");
        save(
            &dir,
            Which::Launcher,
            &WindowState { fullscreen: false, maximised: false, width: Some(1024), height: Some(768) },
        )
        .unwrap();
        let back = load(&dir, Which::Launcher);
        assert_eq!(back.width, Some(1024));
        assert_eq!(back.height, Some(768));
    }

    #[test]
    fn a_config_written_before_the_size_fields_existed_still_loads() {
        // Older files hold only `fullscreen`; `#[serde(default)]` makes them load.
        let dir = scratch("older-schema");
        std::fs::write(path_in(&dir, Which::Launcher), r#"{"fullscreen":true}"#).unwrap();
        let state = load(&dir, Which::Launcher);
        assert!(state.fullscreen);
        assert_eq!(state.width, None);
    }

    #[test]
    fn an_out_of_range_size_is_discarded_rather_than_handed_to_gtk() {
        // `fit_within` clamps a size with `min`, which a negative value slips past.
        let dir = scratch("out-of-range");
        std::fs::write(path_in(&dir, Which::Launcher), r#"{"fullscreen":false,"width":-1,"height":0}"#).unwrap();
        let state = load(&dir, Which::Launcher);
        assert_eq!(state.width, None, "a negative width must not reach the window");
        assert_eq!(state.height, None, "a zero height must not reach the window");

        std::fs::write(path_in(&dir, Which::Launcher), r#"{"fullscreen":false,"width":99999999,"height":600}"#)
            .unwrap();
        let state = load(&dir, Which::Launcher);
        assert_eq!(state.width, None, "an implausibly large width must not reach the window");
        assert_eq!(state.height, Some(600), "a plausible sibling field must survive the check");
    }

    #[test]
    fn one_profiles_window_state_is_not_anothers() {
        let root = scratch("isolation");
        let testing = root.join("testing");
        let main = root.join("main");
        std::fs::create_dir_all(&testing).unwrap();
        std::fs::create_dir_all(&main).unwrap();

        // The exact scenario the task this file answers named: fullscreen set
        // while poking at a throwaway profile must not follow onto the one
        // somebody actually plays on.
        save(
            &testing,
            Which::Launcher,
            &WindowState { fullscreen: true, maximised: false, width: Some(3440), height: Some(1440) },
        )
        .unwrap();
        assert!(load(&testing, Which::Launcher).fullscreen);
        assert!(!load(&main, Which::Launcher).fullscreen, "a neighbouring profile must not inherit this");
        assert_eq!(load(&main, Which::Launcher).width, None);
    }

    #[test]
    fn the_launcher_and_the_game_window_do_not_share_a_record() {
        // The complaint this answers, in one assertion: a maximised launcher
        // must not decide how the window somebody plays in opens.
        let dir = scratch("two-windows");
        save(
            &dir,
            Which::Launcher,
            &WindowState { fullscreen: false, maximised: true, width: Some(540), height: Some(340) },
        )
        .unwrap();
        save(
            &dir,
            Which::Game,
            &WindowState { fullscreen: true, maximised: false, width: Some(1920), height: Some(1080) },
        )
        .unwrap();

        assert_ne!(path_in(&dir, Which::Launcher), path_in(&dir, Which::Game));
        let launcher = load(&dir, Which::Launcher);
        let game = load(&dir, Which::Game);
        assert!(launcher.maximised && !launcher.fullscreen);
        assert!(game.fullscreen && !game.maximised);
        assert_eq!(launcher.width, Some(540));
        assert_eq!(game.width, Some(1920));
    }

    #[test]
    fn a_maximised_choice_round_trips() {
        let dir = scratch("maximised-roundtrip");
        save(
            &dir,
            Which::Game,
            &WindowState { fullscreen: false, maximised: true, width: Some(800), height: Some(600) },
        )
        .unwrap();
        let back = load(&dir, Which::Game);
        assert!(back.maximised);
        assert_eq!(back.width, Some(800));
    }

    #[test]
    fn a_file_written_before_maximised_existed_still_loads() {
        // Every profile that has a `window.json` today has one without this
        // field. `#[serde(default)]` is what makes that keep working, and this
        // is the assertion that says so.
        let dir = scratch("older-schema-maximised");
        std::fs::write(path_in(&dir, Which::Launcher), r#"{"fullscreen":true,"width":900}"#).unwrap();
        let state = load(&dir, Which::Launcher);
        assert!(state.fullscreen);
        assert!(!state.maximised);
        assert_eq!(state.width, Some(900));
    }

    // No test sets `CORDIAL_WINDOW_STATE`: it is process-wide and the other tests
    // run in parallel threads of the same process.
}
