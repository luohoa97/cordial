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
use cordial_shell::i18n::{fill, noop, tr};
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
        tr("Roblox is open on profile “{profile}”. Close that window first, then press Sign In.")
    } else if offer.is_new() {
        tr("It will be signed in on a new profile, “{profile}”.")
    } else {
        tr("It will be signed in on profile “{profile}”, where nobody is signed in now.")
    };
    let place = fill(&place, &[("profile", &profile)]);
    let warning = tr("Your browser opened Roblox with this account. Only sign in if @{name} is your account and \
                      you pressed Play yourself.");
    let dialog = adw::AlertDialog::builder()
        .heading(fill(&tr("Sign in as @{name}?"), &[("name", &name)]))
        .body(format!("{}\n\n{place}", fill(&warning, &[("name", &name)])))
        .build();
    dialog.add_response("cancel", &tr("Cancel"));
    dialog.add_response(YES, &tr("Sign In"));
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
/// change that. Once the browser is open it says what is left to do there: the
/// dialog that said so is gone by then, and a launcher that shows nothing looks as
/// though the button did nothing.
#[derive(Clone)]
pub(super) struct SignedOutBar {
    banner: adw::Banner,
    /// The bar about a waiting link, which goes before this one.
    join: adw::Banner,
    nobody: Rc<Cell<bool>>,
    /// The browser was opened to sign in, and no link has come from it yet.
    waiting: Rc<Cell<bool>>,
    /// How many times [`SignedOutBar::refresh`] has asked.
    asked: Rc<Cell<u32>>,
    config: Rc<RefCell<ShellConfig>>,
}

fn show(banner: &adw::Banner, join: &adw::Banner, nobody: bool, waiting: bool) {
    let (title, button) = if waiting {
        (tr("In your browser, press Play on any game to finish signing in"), tr("Cancel"))
    } else {
        (tr("Nobody is signed in on this profile"), tr(START))
    };
    let revealed = (waiting || nobody) && !join.is_revealed();
    // Not while it goes, or the old words flash past in the closing bar.
    if revealed {
        banner.set_title(&title);
        banner.set_button_label(Some(&button));
    }
    banner.set_revealed(revealed);
}

impl SignedOutBar {
    pub(super) fn new(config: Rc<RefCell<ShellConfig>>, join: &adw::Banner) -> Self {
        let bar = SignedOutBar {
            banner: adw::Banner::new(""),
            join: join.clone(),
            nobody: Rc::default(),
            waiting: Rc::default(),
            asked: Rc::default(),
            config,
        };
        let (weak, nobody, waiting) = (bar.banner.downgrade(), bar.nobody.clone(), bar.waiting.clone());
        let link = move |join: &adw::Banner| {
            // Any link ends the wait: it is what the wait was for, or the user has
            // moved on to something else.
            if join.is_revealed() {
                waiting.set(false);
            }
            if let Some(banner) = weak.upgrade() {
                show(&banner, join, nobody.get(), waiting.get());
            }
        };
        join.connect_revealed_notify(link.clone());
        // An earlier link may still be waiting, and then the bar is up already and
        // only its words change.
        join.connect_title_notify(link);
        let (join, nobody, waiting) = (join.clone(), bar.nobody.clone(), bar.waiting.clone());
        bar.banner.connect_button_clicked(move |banner| {
            if waiting.replace(false) {
                show(banner, &join, nobody.get(), false);
            } else {
                let _ = banner.activate_action(ACTION, None);
            }
        });
        bar
    }

    /// The browser is open: say what to do there until a link comes, or Cancel.
    pub(super) fn wait_for_play(&self) {
        self.waiting.set(true);
        show(&self.banner, &self.join, self.nobody.get(), true);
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
        let turn = bar.asked.get() + 1;
        bar.asked.set(turn);
        glib::spawn_future_local(async move {
            let nobody = match dir {
                Some(dir) => gio::spawn_blocking(move || browser_account::signed_out(&dir)).await.unwrap_or(false),
                None => false,
            };
            // An earlier question can be answered later, with what was true before.
            if bar.asked.get() == turn && bar.config.borrow().profile == chosen {
                bar.nobody.set(nobody);
                show(&bar.banner, &bar.join, nobody, bar.waiting.get());
            }
        });
    }
}

/// What the bar and the profile menu call it, and the action both activate.
pub(crate) const START: &str = noop("Sign In with Browser…");
pub(crate) const ACTION: &str = "win.browser-sign-in";

/// Say what to do in the browser, and open Roblox in it.
pub(super) fn explain(window: &adw::Window, bar: &SignedOutBar) {
    let (window, bar) = (window.clone(), bar.clone());
    glib::spawn_future_local(async move {
        let in_flatpak = std::path::Path::new("/.flatpak-info").exists();
        let handler = gio::spawn_blocking(move || doctor::browser_handler(in_flatpak)).await;
        let mut body = tr("Sign in on roblox.com, open any game and press Play. Your browser then opens Cordial, \
                           which asks whether to sign that account in here.");
        // Or Play opens Sober, say, and nothing at all happens here.
        if handler.is_ok_and(|check| check.level == Level::Warn) {
            body += "\n\n";
            body +=
                &tr("Right now the website's Play button does not open Cordial. Report a Problem in the main menu \
                         shows what it opens and how to change that.");
        }
        let dialog = adw::AlertDialog::builder().heading(tr("Sign in with your browser")).body(body).build();
        dialog.add_response("cancel", &tr("Cancel"));
        dialog.add_response("open", &tr("Open roblox.com"));
        dialog.set_response_appearance("open", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("open"));
        dialog.set_close_response("cancel");
        if dialog.choose_future(Some(&window)).await != "open" {
            return;
        }
        match gtk::UriLauncher::new("https://www.roblox.com/").launch_future(Some(&window)).await {
            Ok(()) => bar.wait_for_play(),
            Err(e) if e.matches(gtk::DialogError::Dismissed) => {}
            Err(e) => super::alert(window.upcast_ref(), noop("Your browser could not be opened"), e.message(), &[]),
        }
    });
}
