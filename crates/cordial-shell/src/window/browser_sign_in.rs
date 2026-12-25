//! Signing in with the browser (ADR-089): the way to start it, and the question
//! before an account from it is signed in here.

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk::{self, gio};
use libadwaita::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use crate::browser_account::{self, Offer};
use crate::shell_config::ShellConfig;
use cordial_shell::doctor::{self, Level};
use cordial_shell::profile;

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

/// The bar that says nobody is signed in on the chosen profile, with the way to
/// change that.
#[derive(Clone)]
pub(super) struct SignedOutBar {
    banner: adw::Banner,
    /// The bar about a waiting link, which goes before this one.
    join: adw::Banner,
    nobody: Rc<Cell<bool>>,
    config: Rc<RefCell<ShellConfig>>,
}

impl SignedOutBar {
    pub(super) fn new(config: Rc<RefCell<ShellConfig>>, join: &adw::Banner) -> Self {
        let banner = adw::Banner::builder()
            .title("Nobody is signed in on this profile")
            .button_label(START)
            .action_name(ACTION)
            .build();
        let bar = SignedOutBar { banner, join: join.clone(), nobody: Rc::default(), config };
        let weak = (bar.banner.downgrade(), bar.nobody.clone());
        join.connect_revealed_notify(move |join| {
            if let Some(banner) = weak.0.upgrade() {
                banner.set_revealed(weak.1.get() && !join.is_revealed());
            }
        });
        bar
    }

    pub(super) fn banner(&self) -> &adw::Banner {
        &self.banner
    }

    /// Ask again who is signed in, away from this thread: a keyring can take
    /// seconds to say.
    pub(super) fn refresh(&self) {
        let chosen = self.config.borrow().profile.clone();
        // The macOS client signs in by itself and Cordial does not hear of it.
        let unknown =
            crate::launch::effective_runtime(self.config.borrow().game_runtime.as_deref()) == Some("rosemary");
        let dir = profile::dir(&chosen).ok().filter(|_| browser_account::enabled() && !unknown);
        let bar = self.clone();
        glib::spawn_future_local(async move {
            let nobody = match dir {
                Some(dir) => gio::spawn_blocking(move || browser_account::user(&dir).is_none()).await.unwrap_or(false),
                None => false,
            };
            if bar.config.borrow().profile == chosen {
                bar.nobody.set(nobody);
                bar.banner.set_revealed(nobody && !bar.join.is_revealed());
            }
        });
    }
}

/// What the bar and the profile menu call it, and the action both activate.
pub(crate) const START: &str = "Sign In with Browser…";
pub(crate) const ACTION: &str = "win.browser-sign-in";

/// Say what to do in the browser, and open Roblox in it.
pub(super) fn explain(window: &adw::Window) {
    let window = window.clone();
    glib::spawn_future_local(async move {
        let in_flatpak = std::path::Path::new("/.flatpak-info").exists();
        let handler = gio::spawn_blocking(move || doctor::browser_handler(in_flatpak)).await;
        let mut body = "Sign in on roblox.com, open any game and press Play. Your browser then opens Cordial, \
                        which asks whether to sign that account in here."
            .to_string();
        // Or Play opens Sober, say, and nothing at all happens here.
        if let Some(check) = handler.ok().filter(|check| check.level == Level::Warn) {
            body +=
                &format!("\n\nRight now {}. Report a Problem in the main menu shows how to change that.", check.what);
        }
        let dialog = adw::AlertDialog::builder().heading("Sign in with your browser").body(body).build();
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("open", "Open roblox.com");
        dialog.set_response_appearance("open", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("open"));
        dialog.set_close_response("cancel");
        if dialog.choose_future(Some(&window)).await != "open" {
            return;
        }
        if let Err(e) = gtk::UriLauncher::new("https://www.roblox.com/").launch_future(Some(&window)).await {
            if !e.matches(gtk::DialogError::Dismissed) {
                super::alert(window.upcast_ref(), "Your browser could not be opened", e.message());
            }
        }
    });
}
