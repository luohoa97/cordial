//! Decisions about a game window that must be the same for every runtime.
//!
//! The Android window and Rosemary's GTK host each re-implemented these and
//! drifted: Rosemary had Ctrl+Q and no F11, Android had F11 and no Ctrl+Q.
//! Everything here is pure -- no GTK, no Wayland objects, no engine -- so both
//! hosts can depend on it and a test pins the behaviour once. The lock state
//! machine and key translation stay with each host because they touch its
//! own objects (ADR-001: nothing here reaches into an engine).

/// Which surface a pointer lock should be requested on.
///
/// A lock on the canvas subsurface is the default, but KWin and Hyprland only
/// behave with one on the toplevel, so those pick it. `chosen` is the user's
/// override (`toplevel` or `canvas`); `hyprland` is whether
/// `HYPRLAND_INSTANCE_SIGNATURE` is set. Returns true for the toplevel.
pub fn lock_on_toplevel(chosen: &str, desktop: &str, session: &str, hyprland: bool) -> bool {
    match chosen {
        "toplevel" => return true,
        "canvas" => return false,
        _ => {}
    }
    let named = |what: &str| {
        let (d, s) = (desktop.to_ascii_lowercase(), session.to_ascii_lowercase());
        d.contains(what) || s.contains(what)
    };
    named("kde") || named("plasma") || named("hyprland") || hyprland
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

/// The host chord in a GTK key press, if any.
///
/// F11 toggles fullscreen with no modifiers other than the locks. Ctrl+Q quits
/// with nothing else held. Ctrl+W is deliberately not one: Control is crouch
/// or sprint in many games and W is forward, so closing on it would end a
/// session in the middle of play.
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
    use super::*;
    use gdk_state::*;

    #[test]
    fn the_lock_surface_follows_the_desktop_unless_overruled() {
        assert!(lock_on_toplevel("", "KDE", "", false));
        assert!(lock_on_toplevel("", "", "plasma", false));
        assert!(lock_on_toplevel("", "", "", true));
        assert!(!lock_on_toplevel("", "GNOME", "gnome", false));
        assert!(lock_on_toplevel("toplevel", "GNOME", "", false));
        assert!(!lock_on_toplevel("canvas", "KDE", "", true));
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
