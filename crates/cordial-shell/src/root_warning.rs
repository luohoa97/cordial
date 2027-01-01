//! What running as root costs, said before it costs it. Root is not refused,
//! since FreeBSD's linuxulator has no other user, but each consequence looks
//! like an unrelated bug: no session bus, so no keyring and a 0600 cookie file
//! holding the account; no PipeWire, so the engine `abort()`s at experience
//! start, which looks like a crash; no GameMode or accessibility bus.

use cordial_shell::i18n::tr;

use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::prelude::*;

/// Whether this process is running as root.
pub fn running_as_root() -> bool {
    // SAFETY: `geteuid` takes no arguments, touches no memory and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// Ask before launching as root. Deliberately not remembered: the risk to the
/// account stays true on that machine.
pub fn confirm(window: &gtk::Window, proceed: impl Fn() + 'static) {
    let dialog = adw::AlertDialog::builder()
        .heading(tr("Running as root"))
        .body(tr("Roblox will have no sound, and the engine stops when an experience \
             starts if it cannot open an audio device.\n\n\
             Your sign-in is also saved to a plain file instead of the keyring, \
             so anything that can read your files can take the account.\n\n\
             This happens because root usually has no desktop session for \
             PipeWire and the keyring to live in. If you can run Cordial as \
             an ordinary user, do that instead."))
        .build();
    dialog.add_response("cancel", &tr("Cancel"));
    dialog.add_response("proceed", &tr("Launch Anyway"));
    dialog.set_response_appearance("proceed", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.connect_response(None, move |_, response| {
        if response == "proceed" {
            proceed();
        }
    });
    dialog.present(Some(window));
}
