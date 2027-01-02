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

use std::os::unix::net::UnixStream;
use std::path::Path;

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
/// An empty `WAYLAND_DISPLAY` is no compositor. With an X display to fall back on,
/// neither is one that does not answer (`connects`), nor a gamescope socket, which
/// cannot host the subsurface. Without one, the Wayland attempt is still made, so
/// that it says why it failed.
pub fn wayland_usable(
    wayland_display: Option<&str>,
    display: Option<&str>,
    marker: Option<&str>,
    connects: bool,
) -> bool {
    if !wayland_display.is_some_and(|v| !v.is_empty()) {
        return false;
    }
    !display.is_some_and(|v| !v.is_empty()) || (connects && !inside(marker))
}

/// Whether anything answers on the socket libwayland would open for this
/// `WAYLAND_DISPLAY`. An inherited `WAYLAND_SOCKET` is used instead of the name,
/// and is taken on trust.
pub fn connects(wayland_display: &str, runtime_dir: Option<&Path>) -> bool {
    if std::env::var_os("WAYLAND_SOCKET").is_some() {
        return true;
    }
    let name = Path::new(wayland_display);
    let socket = match runtime_dir {
        _ if name.is_absolute() => name.to_path_buf(),
        Some(dir) => dir.join(name),
        None => return false,
    };
    UnixStream::connect(socket).is_ok()
}

/// [`wayland_usable`] for this process.
pub fn wayland_usable_here() -> bool {
    let get = |k: &str| std::env::var(k).ok();
    let name = get("WAYLAND_DISPLAY");
    let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR");
    let answers = name.as_deref().is_some_and(|n| connects(n, runtime_dir.as_deref().map(Path::new)));
    wayland_usable(name.as_deref(), get("DISPLAY").as_deref(), get(MARKER).as_deref(), answers)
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
        // What gamescope exports without --expose-wayland.
        assert!(!wayland_usable(Some(""), Some(":2"), Some("gamescope-0"), true));
        // And the same for any parent that blanked it rather than removing it.
        assert!(!wayland_usable(Some(""), Some(":0"), None, true));
    }

    #[test]
    fn a_real_compositor_is_used() {
        assert!(wayland_usable(Some("wayland-0"), Some(":0"), None, true));
        assert!(wayland_usable(Some("wayland-1"), None, None, true));
    }

    #[test]
    fn gamescopes_own_wayland_socket_is_not_one_the_game_can_embed_in() {
        // --expose-wayland: WAYLAND_DISPLAY=gamescope-0, no wl_subcompositor.
        assert!(!wayland_usable(Some("gamescope-0"), Some(":2"), Some("gamescope-0"), true));
    }

    #[test]
    fn with_no_x_display_to_fall_back_on_wayland_is_still_tried() {
        // `gamescope --xwayland-count 0`: the Wayland attempt fails by name,
        // which is better than an X11 attempt that fails with no display at all.
        assert!(wayland_usable(Some("gamescope-0"), None, Some("gamescope-0"), true));
        assert!(wayland_usable(Some("gamescope-0"), Some(""), Some("gamescope-0"), true));
    }

    #[test]
    fn nothing_set_is_x11() {
        assert!(!wayland_usable(None, Some(":0"), None, true));
    }

    #[test]
    fn the_marker_must_name_something() {
        assert!(inside(Some("gamescope-0")));
        assert!(!inside(Some("")));
        assert!(!inside(None));
    }

    #[test]
    fn a_compositor_that_does_not_answer_is_passed_over_for_x11() {
        assert!(!wayland_usable(Some("wayland-nope"), Some(":0"), None, false));
        // Nothing to fall back on, so Wayland is tried and says why it failed.
        assert!(wayland_usable(Some("wayland-nope"), None, None, false));
    }

    #[test]
    fn only_a_listening_socket_answers() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!connects("wayland-1", Some(dir.path())));
        let _listener = std::os::unix::net::UnixListener::bind(dir.path().join("wayland-1")).unwrap();
        assert!(connects("wayland-1", Some(dir.path())));
        assert!(connects(dir.path().join("wayland-1").to_str().unwrap(), None));
        assert!(!connects("wayland-1", None));
    }
}
