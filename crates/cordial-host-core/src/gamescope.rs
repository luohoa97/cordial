//! Running inside gamescope. See
//! [ADR-058](../../../docs/adr/ADR-058-partydeck-and-gamescope.md).
//!
//! Cordial's Wayland backend can use neither of the displays gamescope offers.
//! Without `--expose-wayland`, `WAYLAND_DISPLAY` is set but *empty*, so a presence
//! check picks Wayland and GTK fails to start. With it, the compositor has no
//! `wl_subcompositor`, which embedding the engine's surface needs (ADR-011). So
//! the game opens through Xwayland (ADR-024), which costs in-app web views and
//! with them sign-in from inside the window.
//!
//! A pure function, so the launcher's banner, `--doctor` and the loader cannot
//! disagree.

/// The variable gamescope exports to its child and nothing else does: the name
/// of gamescope's own Wayland socket, set whether or not `--expose-wayland` was
/// given.
pub const MARKER: &str = "GAMESCOPE_WAYLAND_DISPLAY";

/// Whether this process is a descendant of a gamescope session.
pub fn inside(marker: Option<&str>) -> bool {
    marker.is_some_and(|v| !v.is_empty())
}

/// Whether there is a Wayland compositor the game can embed into.
///
/// An empty `WAYLAND_DISPLAY` is no compositor. A gamescope socket cannot host
/// the subsurface and is refused too, but only when there is an X display to fall
/// back on: without one, the Wayland attempt at least says why it failed.
pub fn wayland_usable(wayland_display: Option<&str>, display: Option<&str>, marker: Option<&str>) -> bool {
    if !wayland_display.is_some_and(|v| !v.is_empty()) {
        return false;
    }
    !(inside(marker) && display.is_some_and(|v| !v.is_empty()))
}

/// [`wayland_usable`] for this process.
pub fn wayland_usable_here() -> bool {
    let get = |k: &str| std::env::var(k).ok();
    wayland_usable(get("WAYLAND_DISPLAY").as_deref(), get("DISPLAY").as_deref(), get(MARKER).as_deref())
}

/// [`inside`] for this process.
pub fn inside_here() -> bool {
    inside(std::env::var(MARKER).ok().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_wayland_display_is_no_compositor() {
        // What gamescope exports without --expose-wayland, measured 2026-10-15.
        assert!(!wayland_usable(Some(""), Some(":2"), Some("gamescope-0")));
        // And the same for any parent that blanked it rather than removing it.
        assert!(!wayland_usable(Some(""), Some(":0"), None));
    }

    #[test]
    fn a_real_compositor_is_used() {
        assert!(wayland_usable(Some("wayland-0"), Some(":0"), None));
        assert!(wayland_usable(Some("wayland-1"), None, None));
    }

    #[test]
    fn gamescopes_own_wayland_socket_is_not_one_the_game_can_embed_in() {
        // --expose-wayland: WAYLAND_DISPLAY=gamescope-0, no wl_subcompositor.
        assert!(!wayland_usable(Some("gamescope-0"), Some(":2"), Some("gamescope-0")));
    }

    #[test]
    fn with_no_x_display_to_fall_back_on_wayland_is_still_tried() {
        // `gamescope --xwayland-count 0`: the Wayland attempt fails by name,
        // which is better than an X11 attempt that fails with no display at all.
        assert!(wayland_usable(Some("gamescope-0"), None, Some("gamescope-0")));
        assert!(wayland_usable(Some("gamescope-0"), Some(""), Some("gamescope-0")));
    }

    #[test]
    fn nothing_set_is_x11() {
        assert!(!wayland_usable(None, Some(":0"), None));
    }

    #[test]
    fn the_marker_must_name_something() {
        assert!(inside(Some("gamescope-0")));
        assert!(!inside(Some("")));
        assert!(!inside(None));
    }
}
