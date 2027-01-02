//! What the launcher shows when the client stops on its own: a status page,
//! since an alert dialog cannot fold away a couple of hundred lines of output.
//! The detail is behind an expander because the first question is "did it
//! crash", not "why".
//!
//! The output shown is written nowhere new: `launch::pump` keeps a copy in
//! memory, and `launch::redact` replaces `[cookies]` and `[identity]` lines at
//! capture.

use cordial_shell::i18n::{fill, noop, tr};
use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::prelude::*;

/// Whether an exit means something went wrong: a failing status, which includes
/// death by signal. Closing the window and `--run` expiring exit zero, and so do
/// `SIGTERM` and `SIGINT` once the main loop runs; before that they end the
/// process by signal. Losing the X11 connection is the display server's doing
/// although Xlib exits 1 for it.
pub fn is_crash(status: &std::process::ExitStatus, output: &str) -> bool {
    if status.success() {
        return false;
    }

    // A signal is never a clean X11 teardown. The display may print a
    // connection-loss line while the process is already dying, but SIGSEGV,
    // SIGABRT and friends still describe a real process failure.
    if status.code().is_none() {
        return true;
    }

    // The teardown watchdog (issue #52) exits 124 after the user has closed the
    // game and cookies are saved. Its stderr line is required too, so a stray
    // 124 still reaches the crash page.
    if status.code() == Some(cordial_shell::TEARDOWN_TIMEOUT_EXIT)
        && output.contains(cordial_shell::TEARDOWN_TIMEOUT_MARKER)
    {
        return false;
    }

    // Match the stable connection-loss wording rather than exit code 1, which a
    // loader failure also returns.
    let display_shutdown = (output.contains("XIO:") && output.contains("fatal IO error"))
        || (output.contains("X connection to ") && output.contains(" broken"));
    !display_shutdown
}

/// Whether the client did not start because another one holds its profile:
/// `cordial-run` exits 3 for that. Nothing crashed, so it gets no crash page.
pub fn is_profile_refusal(status: &std::process::ExitStatus, output: &str) -> bool {
    status.code() == Some(3) && output.contains("is already open in another Cordial client")
}

/// The exit in one sentence. Signal names come from `ExitStatus`'s own
/// `Display`.
pub fn describe(status: &std::process::ExitStatus) -> String {
    match status.code() {
        Some(code) => fill(&tr("Roblox stopped on its own, with exit code {code}."), &[("code", &code)]),
        None => fill(&tr("Roblox was stopped by the system ({status})."), &[("status", status)]),
    }
}

/// How long a pinned profile's client may run before an exit stops looking like
/// Roblox refusing an old build. **INFERRED**: what the engine shows on that
/// refusal has not been captured. 60 s covers loading and a join attempt, and
/// the hint is worded conditionally.
pub const PINNED_HINT_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);

/// The one line a crash page adds for a pinned profile that stopped soon after
/// it started, or `None`. Roblox enforces a minimum client version server-side
/// and Cordial cannot see it, so this says what to try and not what happened.
pub fn pinned_hint(pinned: bool, ran_for: std::time::Duration) -> Option<&'static str> {
    (pinned && ran_for < PINNED_HINT_WINDOW)
        .then_some(noop("This profile is pinned. If Roblox asked you to update, choose Latest."))
}

/// What the ETC layer logs when an allocation of video memory fails
/// (`android/etc_emulation.rs`).
const OUT_OF_VIDEO_MEMORY: &str = "vulkan-etc: video memory ran out";

/// The line under the title, with an NVIDIA hint only when the client reported
/// rendering on an NVIDIA device or the Flatpak lacks the host's driver. Each
/// hint says "may"; wording and tests are in `cordial_shell::nvidia`.
fn description(
    status: &std::process::ExitStatus,
    output: &str,
    command_line: &str,
    pinned_hint: Option<&str>,
) -> String {
    // Cordial stopped this one itself, so neither the exit code nor any other hint
    // says anything about it.
    if no_settings(output) {
        return tr("Cordial could not download Roblox's settings, so it did not start Roblox. Check your internet connection, then try again.");
    }
    let mut text = describe(status);
    let disk_full = output
        .contains(cordial_shell::UNPACK_DISK_FULL_MARKER)
        .then(|| tr("Cordial could not unpack Roblox: the disk is full. Free some space, then press Play again."));
    let out_of_memory = output
        .contains(OUT_OF_VIDEO_MEMORY)
        .then(|| tr("The graphics card ran out of memory. Try a lower graphics quality or Render scale, and close other programs that use the graphics card."));
    let extra = [
        disk_full,
        out_of_memory,
        cordial_shell::nvidia::crash_hint(output),
        cordial_shell::nvidia::flatpak_gl_here().translated_advice(),
        cordial_shell::vr::crash_hint(command_line),
        pinned_hint.map(tr),
    ];
    for hint in extra.into_iter().flatten() {
        text.push_str("\n\n");
        text.push_str(&hint);
    }
    text
}

/// Whether the client stopped because there were no settings to start with.
fn no_settings(output: &str) -> bool {
    output.contains(cordial_shell::SETTINGS_UNAVAILABLE_MARKER)
}

/// Show the crash, transient for `parent`. `output` is what the client last
/// printed, already redacted. `send_logs` offers to report it (ADR-101).
pub fn present(
    parent: &impl IsA<gtk::Window>,
    status: &std::process::ExitStatus,
    command_line: &str,
    output: &str,
    pinned_hint: Option<&str>,
    send_logs: Option<&adw::SwitchRow>,
    try_again: impl FnOnce() + 'static,
) {
    let offer_retry = no_settings(output);
    let heading = if offer_retry { tr("Roblox did not start") } else { tr("Roblox stopped unexpectedly") };
    let status_page = adw::StatusPage::builder()
        .icon_name("dialog-error-symbolic")
        .title(heading)
        .description(description(status, output, command_line, pinned_hint))
        .build();

    let body = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.set_halign(gtk::Align::Fill);

    // In English, like the output itself: this is what gets pasted into a report.
    let detail = if output.trim().is_empty() {
        // Say so: an empty box looks like the page failed to load.
        format!("Roblox printed nothing before it stopped.\n\nIt was started with:\n{command_line}")
    } else {
        format!("{output}\n\nIt was started with:\n{command_line}")
    };

    // `AdwExpanderRow`, not a bare `GtkExpander`, which looks GTK3-era inside
    // an `AdwStatusPage`.
    let label = gtk::Label::builder()
        .label(&detail)
        .selectable(true)
        .wrap(false)
        .xalign(0.0)
        .yalign(0.0)
        .css_classes(vec!["monospace".to_string()])
        .build();
    // Not wrapped, so a path or symbol name stays on one line. Not focusable,
    // or the selectable label takes the initial focus and opens with the whole
    // log highlighted.
    label.set_focus_on_click(false);
    label.set_can_focus(false);
    label.set_margin_top(8);
    label.set_margin_bottom(8);
    label.set_margin_start(12);
    label.set_margin_end(12);

    let scroller = gtk::ScrolledWindow::builder()
        .min_content_height(260)
        .max_content_height(320)
        .propagate_natural_height(true)
        .hscrollbar_policy(gtk::PolicyType::Automatic)
        .child(&label)
        .build();
    scroller.set_height_request(260);

    let expander =
        adw::ExpanderRow::builder().title(tr("Details")).subtitle(tr("What Roblox printed before it stopped")).build();
    expander.add_row(&scroller);

    // The group is what supplies the card. An `AdwExpanderRow` outside a
    // `AdwPreferencesGroup`/`GtkListBox` is an unstyled row floating on the
    // page, which is the same mistake one layer up.
    let group = adw::PreferencesGroup::new();
    group.add(&expander);
    body.append(&group);
    if let Some(row) = send_logs {
        let group = adw::PreferencesGroup::new();
        group.add(row);
        body.append(&group);
    }

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    buttons.set_halign(gtk::Align::Center);

    // Copies exactly what the expander shows, never more: `launch::redact` runs
    // at capture so that nothing unseen ends up in a paste.
    let copy = gtk::Button::with_label(&tr("Copy details"));
    copy.add_css_class("pill");
    {
        let detail = detail.clone();
        let copy_for_label = copy.clone();
        copy.connect_clicked(move |button| {
            button.clipboard().set_text(&detail);
            // Feedback, because a clipboard write is invisible and the second
            // press of a button that appeared to do nothing is how people end
            // up with the wrong thing pasted.
            copy_for_label.set_label(&tr("Copied"));
        });
    }
    buttons.append(&copy);

    let close = gtk::Button::with_label(&tr("Close"));
    close.add_css_class("pill");
    buttons.append(&close);
    let retry = offer_retry.then(|| gtk::Button::with_label(&tr("Try again")));
    retry.as_ref().unwrap_or(&close).add_css_class("suggested-action");
    if let Some(retry) = &retry {
        retry.add_css_class("pill");
        buttons.append(retry);
    }
    body.append(&buttons);

    status_page.set_child(Some(&body));

    let header = adw::HeaderBar::new();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&status_page));

    let window = adw::Window::builder()
        .transient_for(parent.as_ref())
        .modal(true)
        .title(tr("Roblox stopped"))
        .default_width(680)
        // Tall enough that the expander can open without the buttons falling
        // below the fold -- `instructions.rs` records paying for exactly that
        // mistake with a button nobody could see.
        .default_height(640)
        .content(&toolbar)
        .build();

    let to_close = window.clone();
    close.connect_clicked(move |_| to_close.close());
    if let Some(retry) = retry {
        let window = window.clone();
        let try_again = std::cell::Cell::new(Some(try_again));
        retry.connect_clicked(move |_| {
            window.close();
            if let Some(try_again) = try_again.take() {
                try_again();
            }
        });
    }
    crate::window::close_on_escape(&window);
    window.present();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    #[test]
    fn a_clean_exit_is_not_a_crash() {
        // The requirement that keeps this page out of the way of ordinary use:
        // closing Roblox, or `--run` expiring, must not raise an error window.
        assert!(!is_crash(&ExitStatus::from_raw(0), ""));
    }

    #[test]
    fn a_failing_exit_code_is_a_crash() {
        // `wait`-style encoding: the low byte is the signal, the next is the
        // code. 1 << 8 is "exited with 1".
        let status = ExitStatus::from_raw(1 << 8);
        assert!(is_crash(&status, ""));
        assert!(describe(&status).contains("exit code 1"), "{}", describe(&status));
    }

    #[test]
    fn a_signal_death_is_a_crash_and_is_not_described_as_an_exit_code() {
        // A `SIGSEGV` has no exit code, and must not be described as "exit code
        // 0".
        let status = ExitStatus::from_raw(11); // SIGSEGV, no core flag
        assert!(is_crash(&status, ""));
        let line = describe(&status);
        assert!(!line.contains("exit code"), "{line}");
        assert!(line.contains("stopped by the system"), "{line}");
    }

    #[test]
    fn the_teardown_watchdog_exit_is_not_a_crash_but_a_bare_124_is() {
        let status = ExitStatus::from_raw(124 << 8);
        let line = format!("the engine's {} after 10s", cordial_shell::TEARDOWN_TIMEOUT_MARKER);
        assert!(!is_crash(&status, &line));
        assert!(is_crash(&status, "something else exited 124"));
    }

    #[test]
    fn an_x11_connection_loss_is_not_an_engine_crash() {
        let status = ExitStatus::from_raw(1 << 8);
        assert!(!is_crash(&status, "XIO:  fatal IO error 0 (Success) on X server \":1\""));
    }

    #[test]
    fn an_x11_connection_break_is_not_an_engine_crash() {
        let status = ExitStatus::from_raw(1 << 8);
        assert!(!is_crash(&status, "X connection to :1 broken (explicit kill or server shutdown)."));
    }

    #[test]
    fn a_signal_with_an_x11_line_is_still_a_crash() {
        let status = ExitStatus::from_raw(libc::SIGSEGV);
        assert!(is_crash(&status, "X connection to :1 broken (explicit kill or server shutdown)."));
    }

    #[test]
    fn a_full_disk_is_named_on_the_page_itself() {
        let status = ExitStatus::from_raw(1 << 8);
        let output = format!("ERROR assets: {}: 0 MB free", cordial_shell::UNPACK_DISK_FULL_MARKER);
        let said = description(&status, &output, "cordial-run", None);
        assert!(said.contains("the disk is full. Free some space"), "{said}");
        assert!(!description(&status, "", "cordial-run", None).contains("disk"));
    }

    #[test]
    fn missing_settings_are_said_in_place_of_a_crash() {
        let status = ExitStatus::from_raw(1 << 8);
        let output = format!("ERROR flags: {} (nothing: timeout)", cordial_shell::SETTINGS_UNAVAILABLE_MARKER);
        let said = description(&status, &output, "cordial-run", Some("This profile is pinned."));
        assert!(said.contains("could not download Roblox's settings"), "{said}");
        assert!(!said.contains("exit code") && !said.contains("pinned"), "{said}");
        assert!(is_crash(&status, &output), "the page has to be shown");
    }

    #[test]
    fn running_out_of_video_memory_is_named_on_the_page() {
        let status = ExitStatus::from_raw(libc::SIGTRAP);
        let output = " WARN vulkan: vulkan-etc: video memory ran out. Textures stay compressed next time";
        let said = description(&status, output, "cordial-run", None);
        assert!(said.contains("The graphics card ran out of memory"), "{said}");
        assert!(!description(&status, "", "cordial-run", None).contains("graphics card ran out"));
    }

    #[test]
    fn a_profile_refusal_is_told_from_a_crash() {
        let refusal = cordial_shell::profile::Error::Busy("default".into(), None).to_string();
        let exit = |code: i32| ExitStatus::from_raw(code << 8);
        assert!(is_profile_refusal(&exit(3), &refusal));
        assert!(!is_profile_refusal(&exit(3), ""));
        assert!(!is_profile_refusal(&exit(1), &refusal));
    }

    /// Only a pinned profile, and only for an exit soon after the start.
    #[test]
    fn the_pinned_hint_is_for_a_pinned_profile_that_stopped_early() {
        use std::time::Duration;
        let said = pinned_hint(true, Duration::from_secs(8)).expect("pinned and early");
        assert!(said.contains("pinned") && said.contains("choose Latest"), "{said}");
        assert!(said.contains("If Roblox asked"), "it must not claim what it did not see: {said}");
        assert_eq!(pinned_hint(false, Duration::from_secs(8)), None, "following Latest");
        assert_eq!(pinned_hint(true, Duration::from_secs(600)), None, "a long session is not this");
    }
}
