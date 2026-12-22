//! Two Cordial clients, on two different profiles, running at once.
//!
//! ADR-012's `flock` refuses two clients on *one* profile, which would corrupt
//! storage. Two different profiles are allowed, but Roblox's own enforcement
//! watches for two sessions from one machine and the account is what is at
//! risk. So this warns rather than refuses: Cordial cannot tell a legitimate
//! second profile from one Roblox would flag.
//!
//! Unlike `root_warning`, it is shown once and remembered. It is a plain
//! sentence that stays understood, people who multi-instance do so every
//! session, and a dialog on each launch would be clicked past. Root's hazards
//! are silent and technical and cost a fresh hour each time.
//!
//! The flag is `ShellConfig::multi_instance_warning_seen` in `shell.json`, above
//! every profile: kept per profile like `plugin-consent-seen.json`, it would
//! fire again exactly when somebody creates a second one.
//!
//! Detection is `profile::other_profile_is_running`, which asks the kernel
//! whether a lock is held rather than whether a `.lock` file was left behind.

use crate::shell_config::ShellConfig;
use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

/// Ask before launching a second profile alongside one already running.
/// `proceed` runs only if the user accepts, and acceptance is written to
/// `shell.json` before it runs so the dialog does not return on the next
/// launch.
pub fn confirm(window: &gtk::Window, config: &Rc<RefCell<ShellConfig>>, proceed: impl Fn() + 'static) {
    let dialog = adw::AlertDialog::builder()
        .heading("Warning")
        .body(
            "Multi-instancing can get you banned on Roblox. It is not a supported feature \
             and may lead to account ban waves.\n\n\
             Maintainers and contributors are not responsible if your account gets banned.",
        )
        .build();
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("proceed", "Accept");
    dialog.set_response_appearance("proceed", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let config = config.clone();
    dialog.connect_response(None, move |d, response| {
        d.close();
        if response == "proceed" {
            mark_seen(&config);
            proceed();
        }
    });
    dialog.present(Some(window));
}

/// Record acceptance so the warning does not show again. Best-effort: a
/// write that fails leaves the in-memory flag set for the rest of this
/// process (so this launch and this session do not re-ask), and only a
/// failure to persist would bring the dialog back on a later run — reported
/// rather than escalated, on the same footing as every other `shell.json`
/// write in this crate.
fn mark_seen(config: &Rc<RefCell<ShellConfig>>) {
    config.borrow_mut().multi_instance_warning_seen = true;
    let path = crate::shell_config::path();
    if let Err(e) = crate::shell_config::save(&path, &config.borrow()) {
        tracing::warn!(
            target: "settings",
            "could not save {} ({e}); the warning may show again",
            path.display()
        );
    }
}
