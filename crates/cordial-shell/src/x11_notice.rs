//! The launcher's notice that the game will open on X11, the rougher backend
//! (ADR-024), with a press to the report screen.
//!
//! The backend is the loader's decision, not this window's GDK display:
//! `GDK_BACKEND=x11` over Wayland still runs the game on Wayland. [`uses_x11`]
//! applies the loader's rule.

use cordial_shell::i18n::{noop, tr};
use gtk4 as gtk;
use gtk4::prelude::*;

/// The action the notice and the primary menu share.
pub const REPORT_ACTION: &str = "win.report";

/// The tooltip, which is also what a screen reader says.
pub const TEXT: &str =
    noop("X11 support is buggy. If something goes wrong, try Wayland, or click to report a problem.");

/// Whether the game will open on X11. Takes presence rather than reading the
/// process-wide environment, so it can be tested.
pub fn uses_x11(cordial_x11_set: bool, wayland_display_set: bool) -> bool {
    // One rule, in the library, because the doctor states it too.
    cordial_shell::doctor::uses_x11(cordial_x11_set, wayland_display_set)
}

/// [`uses_x11`] for this process.
pub fn running_on_x11() -> bool {
    // "Is there a compositor" is the library's rule, not "is the variable set":
    // gamescope exports an empty one (ADR-058).
    uses_x11(std::env::var_os("CORDIAL_X11").is_some(), cordial_shell::gamescope::wayland_usable_here())
}

/// An icon for the header bar, shown only when `x11` is true. Not a banner: that
/// took a row of the window on every start, for something there is often no way
/// to change.
pub fn build(x11: bool) -> gtk::Button {
    let button = gtk::Button::from_icon_name("dialog-warning-symbolic");
    button.set_tooltip_text(Some(&tr(TEXT)));
    button.set_action_name(Some(REPORT_ACTION));
    button.set_visible(x11);
    button
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The button has to reach the same screen the menu does, so the action it
    /// names is the one `window.rs` registers. A rename that missed one side
    /// would leave a button that does nothing.
    #[test]
    fn the_button_names_the_report_action() {
        assert_eq!(REPORT_ACTION, "win.report");
    }
}
