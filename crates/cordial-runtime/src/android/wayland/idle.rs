//! Holding the screen on during a game, with `zwp_idle_inhibit_manager_v1`
//! (ADR-091). A desktop may not count controller input as activity, and
//! GameMode, the only other hold, is optional.

use std::ffi::c_void;
use std::sync::atomic::Ordering;

use super::protocol::{
    IDLE_INHIBITOR_DESTROY, IDLE_INHIBITOR_INTERFACE, IDLE_INHIBIT_MANAGER_CREATE_INHIBITOR, WL_MARSHAL_FLAG_DESTROY,
};
use super::{current, WaylandWindow};
use crate::android::input::{keepalive_wanted, ThrottleWhen};

/// In an experience, with a window somebody can be looking at. The idle
/// keepalive's test of that, which already allows for Mutter's sticky
/// `SUSPENDED`.
fn wanted(in_experience: bool, focused: Option<bool>, visible: Option<bool>) -> bool {
    in_experience && keepalive_wanted(ThrottleWhen::Visible, focused, visible)
}

/// Make or drop the inhibitor to match. For the pump thread, every tick. There
/// is no window here on X11, so nothing holds the screen there.
pub fn hold_screen(in_experience: bool, focused: Option<bool>, visible: Option<bool>) {
    if let Some(w) = current() {
        w.set_idle_inhibitor(wanted(in_experience, focused, visible));
    }
}

impl WaylandWindow {
    /// On the canvas and not the toplevel: Mutter honours an inhibitor only while
    /// its surface is unobscured, and in fullscreen the canvas covers the whole
    /// toplevel (`INFERRED` from Mutter's source). KWin counts a
    /// subsurface's.
    fn set_idle_inhibitor(&self, on: bool) {
        let up = self.idle_inhibitor.load(Ordering::Relaxed);
        if self.idle_inhibit_manager.is_null() || on != up.is_null() {
            return;
        }
        let next = if on {
            // SAFETY: the manager and the canvas are live proxies, and
            // `create_inhibitor` is "no".
            unsafe {
                (self.wl.marshal_flags)(
                    self.idle_inhibit_manager,
                    IDLE_INHIBIT_MANAGER_CREATE_INHIBITOR,
                    &IDLE_INHIBITOR_INTERFACE,
                    1,
                    0,
                    std::ptr::null_mut::<c_void>(),
                    self.surface,
                )
            }
        } else {
            // SAFETY: `up` is the live inhibitor and `destroy` is its destructor.
            unsafe {
                (self.wl.marshal_flags)(up, IDLE_INHIBITOR_DESTROY, std::ptr::null(), 1, WL_MARSHAL_FLAG_DESTROY)
            };
            std::ptr::null_mut()
        };
        self.idle_inhibitor.store(next, Ordering::Relaxed);
        // SAFETY: GTK's display, live for the process.
        unsafe { (self.wl.flush)(self.display) };
        tracing::debug!(target: "wayland", "holding the screen on: {on}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_game_in_a_window_that_can_be_seen_holds_the_screen() {
        // The home page, however visible.
        assert!(!wanted(false, Some(true), Some(true)));
        assert!(wanted(true, Some(true), Some(true)));
        // Unfocused on a second monitor is still being watched.
        assert!(wanted(true, Some(false), Some(true)));
        // Minimised.
        assert!(!wanted(true, Some(false), Some(false)));
        // Focused beats a `SUSPENDED` Mutter never cleared.
        assert!(wanted(true, Some(true), Some(false)));
        // Not known yet, during bring-up.
        assert!(wanted(true, None, None));
    }
}
