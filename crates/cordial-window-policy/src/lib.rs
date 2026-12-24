//! Game window decisions that must be the same for every runtime. Pure: no GTK,
//! Wayland objects or engine (ADR-001). The lock state machine and key
//! translation stay with each host.

/// Which surface to request a pointer lock on, `true` for the toplevel. The
/// canvas subsurface is the default, but KWin only behaves with the toplevel, and
/// sway only activates a lock on the focused surface, which is the toplevel.
/// `chosen` is the user's override (`toplevel` or `canvas`). Hyprland 0.57 is not
/// decided here: the Android window starts on the canvas and tries the toplevel
/// if nothing answers (ADR-060).
pub fn lock_on_toplevel(chosen: &str, desktop: &str, session: &str) -> bool {
    match chosen {
        "toplevel" => return true,
        "canvas" => return false,
        _ => {}
    }
    let named = |what: &str| {
        let (d, s) = (desktop.to_ascii_lowercase(), session.to_ascii_lowercase());
        d.contains(what) || s.contains(what)
    };
    named("kde") || named("plasma") || named("sway")
}

/// How much of a monitor to leave for panels. Wayland offers no work area, so
/// this is about twice GNOME's 37 px top bar.
pub const MONITOR_ALLOWANCE: i32 = 96;

/// Clamp a requested window size (logical pixels) to one monitor. The floors
/// stop a tiny monitor giving zero or less, which GTK reads as no default size.
pub fn fit_within(requested: (i32, i32), monitor: (i32, i32)) -> (i32, i32) {
    let max_w = (monitor.0 - MONITOR_ALLOWANCE).max(320);
    let max_h = (monitor.1 - MONITOR_ALLOWANCE).max(240);
    (requested.0.min(max_w), requested.1.min(max_h))
}

/// The smallest monitor, by width then height. A Wayland client cannot know which
/// output its toplevel lands on, so only the smallest bound fits them all.
pub fn smallest_monitor(monitors: &[(i32, i32)]) -> Option<(i32, i32)> {
    monitors.iter().copied().min_by_key(|&(w, h)| (w, h))
}

/// Whether the toplevel's input region should cover the canvas too: for a modal
/// dialog, or while the pointer lock is on the toplevel, which activates only
/// inside its input region (KWin, Hyprland). The engine's subsurface keeps its
/// own region above, so clicks still reach the game. Not while the canvas is
/// see-through, which needs the cut-out for the editor.
pub fn claims_whole_window(dialog_up: bool, canvas_in_input_region: bool, see_through: bool) -> bool {
    dialog_up || (canvas_in_input_region && !see_through)
}

/// The sizes the host's opaque and input regions were last written for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionSizes {
    pub window: (i32, i32),
    pub surface: (i32, i32),
}

/// Whether the regions want writing again because a size changed. GDK resends the
/// last opaque region with every configure, so a shrinking drag leaves a stale,
/// wider one and black corners. Writing only when the canvas moves misses this,
/// as the window can resize while the canvas does not.
pub fn region_sizes_changed(last: Option<RegionSizes>, now: RegionSizes) -> bool {
    last != Some(now)
}

/// GDK modifier bits, as a GTK key handler reports them.
pub mod gdk_state {
    pub const SHIFT: u32 = 1 << 0;
    pub const CONTROL: u32 = 1 << 2;
    pub const ALT: u32 = 1 << 3;
    pub const SUPER: u32 = 1 << 26;
    pub const HYPER: u32 = 1 << 27;
    pub const META: u32 = 1 << 28;
}

/// A key the host keeps for itself instead of passing to the game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostChord {
    ToggleFullscreen,
    Quit,
}

const KEYVAL_F11: u32 = 0xffc8;
const KEYVAL_Q: u32 = 0x071;

/// The host chord in a GTK key press: F11 (fullscreen) or Ctrl+Q (quit), with
/// nothing else held but locks. Not Ctrl+W, since Control and W are crouch or
/// sprint and forward in many games.
pub fn host_chord(keyval: u32, state: u32) -> Option<HostChord> {
    use gdk_state::*;
    let others = SHIFT | ALT | SUPER | HYPER | META;
    if keyval == KEYVAL_F11 && state & (CONTROL | others) == 0 {
        return Some(HostChord::ToggleFullscreen);
    }
    (keyval == KEYVAL_Q && state & CONTROL != 0 && state & others == 0).then_some(HostChord::Quit)
}

#[cfg(test)]
mod tests {
    #[test]
    fn regions_are_rewritten_when_only_the_window_shrinks() {
        use super::{region_sizes_changed, RegionSizes};
        let wide = RegionSizes { window: (700, 500), surface: (740, 540) };
        let narrow = RegionSizes { window: (581, 500), surface: (621, 540) };
        assert!(region_sizes_changed(None, wide));
        assert!(!region_sizes_changed(Some(wide), wide));
        assert!(region_sizes_changed(Some(wide), narrow));
    }

    use super::*;
    use gdk_state::*;

    #[test]
    fn the_lock_surface_follows_the_desktop_unless_overruled() {
        assert!(lock_on_toplevel("", "KDE", ""));
        assert!(lock_on_toplevel("", "", "plasma"));
        assert!(lock_on_toplevel("", "sway:wlroots", ""));
        assert!(!lock_on_toplevel("", "labwc:wlroots", ""));
        assert!(!lock_on_toplevel("", "Hyprland", "hyprland"));
        assert!(!lock_on_toplevel("", "GNOME", "gnome"));
        assert!(lock_on_toplevel("toplevel", "GNOME", ""));
        assert!(!lock_on_toplevel("canvas", "KDE", ""));
    }

    #[test]
    fn a_window_is_clamped_to_the_smallest_monitor_with_floors() {
        // Dual-head 3440x1440 + 1920x1200: the 5360-wide total ran off a screen.
        let small = smallest_monitor(&[(3440, 1440), (1920, 1200)]).unwrap();
        assert_eq!(fit_within((2560, 1440), small), (1824, 1104));
        assert_eq!(fit_within((800, 600), small), (800, 600));
        assert_eq!(fit_within((800, 600), (100, 100)), (320, 240));
        assert_eq!(smallest_monitor(&[]), None);
    }

    #[test]
    fn the_toplevel_claims_the_canvas_for_a_dialog_or_a_toplevel_lock() {
        assert!(claims_whole_window(true, false, false));
        assert!(claims_whole_window(false, true, false));
        assert!(!claims_whole_window(false, true, true), "an editor wants its cut-out");
        assert!(!claims_whole_window(false, false, false));
    }

    #[test]
    fn f11_and_ctrl_q_are_the_hosts_and_nothing_near_them_is() {
        const LOCKS: u32 = (1 << 1) | (1 << 4);
        assert_eq!(host_chord(KEYVAL_F11, 0), Some(HostChord::ToggleFullscreen));
        assert_eq!(host_chord(KEYVAL_F11, LOCKS), Some(HostChord::ToggleFullscreen));
        assert_eq!(host_chord(KEYVAL_F11, ALT), None);
        assert_eq!(host_chord(0x71, CONTROL | LOCKS), Some(HostChord::Quit));
        assert_eq!(host_chord(0x71, 0), None, "a bare Q is the game's");
        assert_eq!(host_chord(0x71, CONTROL | ALT), None);
        assert_eq!(host_chord(0x71, CONTROL | SHIFT), None);
        assert_eq!(host_chord(0x77, CONTROL), None, "Ctrl+W is the game's");
    }
}

/// When a hosted game is held back in the background, in the words
/// `CORDIAL_THROTTLE` carries. Every window host reads the setting through
/// this, so a runtime gets the same meaning of each word without copying it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Throttle {
    /// Only when nobody can see the window. The default, and what an unknown
    /// word means.
    Visible,
    /// Whenever the window lacks the keyboard.
    Unfocused,
    Off,
}

impl Throttle {
    pub fn parse(word: Option<&str>) -> Self {
        match word {
            Some("unfocused") => Throttle::Unfocused,
            Some("off") => Throttle::Off,
            _ => Throttle::Visible,
        }
    }

    /// Whether to hold the game back now.
    pub fn applies(self, focused: bool, hidden: bool) -> bool {
        match self {
            Throttle::Visible => hidden,
            Throttle::Unfocused => !focused,
            Throttle::Off => false,
        }
    }
}

/// How far apart a throttled game's presents are held, for a host that slows a
/// game by pacing them.
pub const THROTTLED_PRESENT_INTERVAL_MS: u64 = 100;

/// Whether a locked camera takes the compositor's accelerated motion, from the
/// words `CORDIAL_POINTER_ACCEL` carries: only `unlocked` asks for raw motion.
pub fn camera_is_accelerated(word: Option<&str>) -> bool {
    word != Some("unlocked")
}

/// Which of a `zwp_relative_pointer_v1` event's two pairs moves a locked
/// camera: the compositor's accelerated one, or the raw one.
pub fn camera_motion<T>(accelerated: bool, accel: (T, T), raw: (T, T)) -> (T, T) {
    if accelerated {
        accel
    } else {
        raw
    }
}

#[cfg(test)]
mod throttle_tests {
    use super::*;

    #[test]
    fn each_word_throttles_in_its_own_case() {
        assert!(Throttle::Visible.applies(true, true) && !Throttle::Visible.applies(false, false));
        assert!(Throttle::Unfocused.applies(false, false) && !Throttle::Unfocused.applies(true, true));
        assert!(!Throttle::Off.applies(false, true));
    }

    #[test]
    fn an_unknown_or_absent_word_is_visible() {
        assert_eq!(Throttle::parse(None), Throttle::Visible);
        assert_eq!(Throttle::parse(Some("sometimes")), Throttle::Visible);
        assert_eq!(Throttle::parse(Some("off")), Throttle::Off);
    }

    #[test]
    fn the_camera_takes_the_pair_the_setting_names() {
        assert_eq!(camera_motion(true, (3, 4), (1, 2)), (3, 4));
        assert_eq!(camera_motion(false, (3, 4), (1, 2)), (1, 2));
    }

    #[test]
    fn only_unlocked_asks_for_raw_camera_motion() {
        assert!(camera_is_accelerated(None) && camera_is_accelerated(Some("always")));
        assert!(!camera_is_accelerated(Some("unlocked")));
    }
}
