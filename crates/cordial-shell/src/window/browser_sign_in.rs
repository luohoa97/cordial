//! Signing in with the browser (ADR-089): the question before an account from it
//! is signed in here.

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::prelude::*;
use std::time::Duration;

use crate::browser_account::Offer;

/// The answer that signs in.
pub(super) const YES: &str = "sign-in";

/// How long the question is up before it can be answered with yes. A page decides
/// when its link opens, and could have the question arrive under a click or a key
/// meant for something else.
const LOOK_FIRST: Duration = Duration::from_secs(1);

/// Whether to sign `offer` in. **This is all that stands between any web page and
/// a login of its choosing**: Roblox's link says nothing about who opened it, so
/// Cordial cannot tell the user's own click from a page signing them in to an
/// account that somebody else can read. So it names the account by the name that
/// is one of a kind, anything but the button is a no, and the button waits.
pub(super) fn question(offer: &Offer, in_use: bool) -> adw::AlertDialog {
    let (name, profile) = (offer.username(), offer.profile());
    let place = if in_use {
        format!("Roblox is open on profile “{profile}”. Close that window first, then press Sign In.")
    } else if offer.is_new() {
        format!("It will be signed in on a new profile, “{profile}”.")
    } else {
        format!("It will be signed in on profile “{profile}”, where nobody is signed in now.")
    };
    let dialog = adw::AlertDialog::builder()
        .heading(format!("Sign in as @{name}?"))
        .body(format!(
            "Your browser opened Roblox with this account. Only sign in if @{name} is your account and \
             you pressed Play yourself.\n\n{place}"
        ))
        .build();
    dialog.add_response("cancel", "Cancel");
    dialog.add_response(YES, "Sign In");
    dialog.set_response_appearance(YES, adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.set_response_enabled(YES, false);
    let waiting = dialog.downgrade();
    glib::timeout_add_local_once(LOOK_FIRST, move || {
        if let Some(dialog) = waiting.upgrade() {
            dialog.set_response_enabled(YES, true);
        }
    });
    dialog
}
