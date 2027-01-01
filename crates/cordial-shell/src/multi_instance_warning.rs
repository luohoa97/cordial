//! Two clients on two different profiles at once. ADR-012's `flock` refuses two
//! on one profile, but two profiles are allowed although Roblox watches for two
//! sessions from one machine, so this warns: Cordial cannot tell which second
//! account it would flag.
//!
//! Shown once, unlike `root_warning`, or people who multi-instance would click
//! past it every time. The flag is `ShellConfig::multi_instance_warning_seen`,
//! above every profile, or it would fire again when somebody creates a second
//! one.

use crate::shell_config::ShellConfig;
use cordial_shell::i18n::tr;
use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::rc::Rc;

/// Ask before launching a second profile alongside a running one. `proceed`
/// runs only on accept, after acceptance is written to `shell.json`.
pub fn confirm(window: &gtk::Window, config: &Rc<RefCell<ShellConfig>>, proceed: impl Fn() + 'static) {
    let dialog = adw::AlertDialog::builder()
        .heading(tr("Warning"))
        .body(tr("Multi-instancing can get you banned on Roblox. It is not a supported feature \
             and may lead to account ban waves.\n\n\
             Maintainers and contributors are not responsible if your account gets banned."))
        .build();
    dialog.add_response("cancel", &tr("Cancel"));
    dialog.add_response("proceed", &tr("Accept"));
    dialog.set_response_appearance("proceed", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let config = config.clone();
    dialog.connect_response(None, move |_, response| {
        if response == "proceed" {
            mark_seen(&config);
            proceed();
        }
    });
    dialog.present(Some(window));
}

/// Record acceptance. If the write fails, this session still does not re-ask.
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
