use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk::gio;
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use super::browser_sign_in;
use crate::browser_account::{self, LaunchTicket, Offer, ProfileMatch, Resolved};
use crate::deep_link;
use crate::shell_config::ShellConfig;
use cordial_shell::i18n::{fill, noop, tr};
use cordial_shell::profile;
use cordial_shell::secrets::Store;

/// A desktop join held until the browser account resolves or the user launches,
/// with a banner so it does not look dropped.
#[derive(Clone)]
pub struct PendingJoin {
    url: Rc<RefCell<Option<Rc<String>>>>,
    profile_match: Rc<RefCell<Option<ProfileMatch>>>,
    /// The question whether to sign the browser's account in, while it is asked.
    question: Rc<RefCell<Option<adw::AlertDialog>>>,
    banner: adw::Banner,
}

impl PendingJoin {
    pub(super) fn new() -> Self {
        let banner = adw::Banner::builder().revealed(false).button_label(tr("Discard")).build();
        let join = PendingJoin {
            url: Rc::default(),
            profile_match: Rc::default(),
            question: Rc::default(),
            banner: banner.clone(),
        };
        {
            // A queued join the user cannot get rid of is a trap: the next
            // launch would carry a link they have changed their mind about, and
            // the only way out would be closing the launcher.
            let (url, profile_match) = (join.url.clone(), join.profile_match.clone());
            banner.connect_button_clicked(move |banner| {
                *url.borrow_mut() = None;
                *profile_match.borrow_mut() = None;
                banner.set_revealed(false);
            });
        }
        join
    }

    /// Show a link as waiting. Replaces whatever was queued: two links means the
    /// second click is the one the user is looking at.
    pub fn queue(&self, url: String) {
        self.withdraw_question();
        self.banner.set_title(&banner_line(&url));
        self.banner.set_revealed(true);
        *self.url.borrow_mut() = Some(Rc::new(url));
        *self.profile_match.borrow_mut() = None;
    }

    /// What the next launch should carry, without consuming it: a launch that
    /// fails must leave the link where it was, or a busy profile would cost the
    /// user the link as well as the launch.
    pub(super) fn peek(&self) -> Option<String> {
        self.url.borrow().as_ref().map(|url| url.as_ref().clone())
    }

    pub(super) fn clear(&self) {
        self.withdraw_question();
        *self.url.borrow_mut() = None;
        *self.profile_match.borrow_mut() = None;
        self.banner.set_revealed(false);
    }

    pub(super) fn invalidate_lookup(&self, selected_profile: &str) {
        self.withdraw_question();
        if let Some(url) = self.peek() {
            // The lookup's answer is dropped from here on, so a banner still
            // saying it is checking would say so for good after a failed launch.
            self.banner.set_title(&banner_line(&url));
            *self.url.borrow_mut() = Some(Rc::new(url));
        }
        if self.profile_match.borrow().as_ref().is_some_and(|profile_match| profile_match.name() != selected_profile) {
            *self.profile_match.borrow_mut() = None;
        }
    }

    pub(super) fn set_profile_match(&self, profile_match: ProfileMatch) {
        *self.profile_match.borrow_mut() = Some(profile_match);
    }

    pub(super) fn matched_store_if_current(
        &self,
        name: &str,
        profile_dir: &std::path::Path,
    ) -> Result<Option<Store>, ()> {
        match self.profile_match.borrow().as_ref() {
            Some(profile_match) if profile_match.still_matches(name, profile_dir) => Ok(Some(profile_match.store())),
            Some(_) => Err(()),
            None => Ok(None),
        }
    }

    pub(super) fn clear_profile_match(&self) {
        *self.profile_match.borrow_mut() = None;
    }

    pub(super) fn banner(&self) -> &adw::Banner {
        &self.banner
    }

    /// Whether `request` is still the link that is waiting. Discard, a launch by
    /// hand and a newer click each end it, the same place clicked twice included.
    fn is_waiting(&self, request: &Rc<String>) -> bool {
        self.url.borrow().as_ref().is_some_and(|url| Rc::ptr_eq(url, request))
    }

    /// Take the question away with the link it was about, answered no. Otherwise
    /// a page could open a second link and have one account's yes count for
    /// another's.
    fn withdraw_question(&self) {
        let question = self.question.take();
        if let Some(question) = question {
            question.force_close();
        }
    }

    /// Ask whether to sign `offer` in and do it, for as long as `request` waits.
    /// `None` is a no, or a failure that has been said.
    async fn sign_in(&self, window: &adw::Window, offer: Offer, request: &Rc<String>) -> Option<ProfileMatch> {
        // Most likely by the client that the user could not sign in to.
        let mut in_use = profile::is_held(offer.profile());
        let offer = Arc::new(offer);
        loop {
            let question = browser_sign_in::question(&offer, in_use);
            self.question.replace(Some(question.clone()));
            let answer = question.choose_future(Some(window)).await;
            if !self.is_waiting(request) {
                return None;
            }
            self.question.take();
            if answer != browser_sign_in::YES {
                return None;
            }
            let accepting = offer.clone();
            match gio::spawn_blocking(move || accepting.accept()).await {
                Ok(Ok(profile_match)) => return Some(profile_match),
                Ok(Err(profile::Error::Busy(..))) => in_use = true,
                Ok(Err(e)) => {
                    super::alert(window.upcast_ref(), noop("The account was not signed in"), &e.to_string(), &[]);
                    return None;
                }
                Err(_) => return None,
            }
        }
    }
}

impl PendingJoin {
    /// Start the waiting game on the server with the fewest players, or on any when
    /// none is found (ADR-098). Play meanwhile joins any.
    pub(super) fn find_emptiest(&self, window: &adw::Window, config: &Rc<RefCell<ShellConfig>>, place: u64) {
        let profile = config.borrow().profile.clone();
        self.find_server(window, config, move || {
            let dir = profile::dir(&profile).ok()?;
            crate::game_search::may_ask(&dir).then(|| browser_account::emptiest_server(place))?
        });
    }

    fn find_server(
        &self,
        window: &adw::Window,
        config: &Rc<RefCell<ShellConfig>>,
        find: impl FnOnce() -> Option<String> + Send + 'static,
    ) {
        // The link already says which server.
        if self.peek().is_some_and(|url| url.contains("&gameInstanceId=")) {
            let _ = window.activate_action("win.launch", None);
            return;
        }
        let Some(request) = self.url.borrow().clone() else { return };
        self.banner.set_title(&tr("Looking for a server… Press Play to start without it."));
        let (join, window, config) = (self.clone(), window.downgrade(), config.clone());
        let chosen = config.borrow().profile.clone();
        glib::spawn_future_local(async move {
            let found = gio::spawn_blocking(find).await.ok().flatten();
            let Some(window) = window.upgrade().filter(|_| join.is_waiting(&request)) else { return };
            // Another profile was picked meanwhile, whose VPN was not checked.
            if config.borrow().profile != chosen {
                join.banner.set_title(&banner_line(&request));
                return;
            }
            match &found {
                // Not which: `launch` lines go into log reports (ADR-101).
                Some(_) => tracing::info!(target: "launch", "asking for a chosen server"),
                None => join.say_any_server(),
            }
            match found {
                Some(server) => join.queue(format!("{request}&gameInstanceId={server}")),
                None => {
                    tracing::warn!(target: "launch", "no server found for the choice in Settings; Roblox picks one")
                }
            }
            let _ = window.activate_action("win.launch", None);
            // Still waiting, so it did not start. By the next try that server can be
            // full or gone.
            if join.peek().is_some_and(|url| url != *request) {
                join.queue(request.to_string());
            }
        });
    }

    fn say_any_server(&self) {
        let toasts = self.banner.ancestor(adw::ToastOverlay::static_type());
        let Some(toasts) = toasts.and_downcast::<adw::ToastOverlay>() else { return };
        let toast = adw::Toast::new(&tr("Roblox picks the server: none was found."));
        // The window that says Roblox is starting covers it for the first seconds.
        toast.set_timeout(10);
        toasts.add_toast(toast);
    }
}

/// What the banner says about a waiting link. `AdwBanner`'s title is Pango
/// markup and this text came from a browser, so it is escaped.
pub(super) fn banner_line(url: &str) -> String {
    let shown = glib::markup_escape_text(&deep_link::summarise(url));
    fill(&tr("Roblox link waiting: {link} — press Play to join"), &[("link", &shown)])
}

/// The running shell, for what happens to it from outside, such as a second
/// invocation's link reaching this window.
pub struct Shell {
    pub(super) window: adw::Window,
    pub(super) join: PendingJoin,
    pub(super) config: Rc<RefCell<ShellConfig>>,
    pub(super) config_path: Rc<PathBuf>,
    pub(super) refresh_profiles: Rc<dyn Fn()>,
}

impl Shell {
    /// Resolve browser joins without opening the picker unless a choice is needed.
    pub fn queue_join(&self, url: String) {
        let selected = self.config.borrow().profile.clone();
        let _task =
            self.queue_with_lookup(url, move |ticket| browser_account::resolve(ticket, &selected).map(Into::into));
    }

    pub(super) fn queue_with_lookup(
        &self,
        url: String,
        lookup: impl FnOnce(LaunchTicket) -> Option<Found> + Send + 'static,
    ) -> Option<glib::JoinHandle<()>> {
        let ticket = browser_account::enabled().then(|| LaunchTicket::parse(&url)).flatten();
        match ticket {
            None => {
                self.join.queue(url);
                self.window.present();
                None
            }
            Some(ticket) => {
                cordial_shell::startup_watch::keep_hidden();
                // Strip before sending anything: a timeout cannot tell us whether
                // Roblox consumed the ticket, so even fallback must not reuse it.
                self.join.queue(ticket.join_url.clone());
                self.join.banner.set_title(&tr("Checking browser account…"));
                let request = self.join.url.borrow().clone()?;
                let join = self.join.clone();
                let config = self.config.clone();
                let chosen = config.borrow().profile.clone();
                let path = self.config_path.clone();
                let refresh = self.refresh_profiles.clone();
                let window = self.window.downgrade();
                Some(glib::MainContext::default().spawn_local(async move {
                    let result = gio::spawn_blocking(move || lookup(ticket)).await;
                    let Some(window) = window.upgrade() else {
                        return;
                    };
                    if !join.is_waiting(&request) {
                        return;
                    }
                    // Another profile chosen meanwhile is the user's own answer.
                    let found = result.unwrap_or_default().filter(|_| config.borrow().profile == chosen);
                    let profile = match found {
                        Some(Found::Profile(name, evidence)) => Some((name, evidence)),
                        Some(Found::Account(offer)) => {
                            window.present();
                            join.sign_in(&window, offer, &request)
                                .await
                                .map(|kept| (kept.name().to_string(), Some(kept)))
                        }
                        None => None,
                    };
                    let waiting = join.is_waiting(&request);
                    match profile {
                        Some((name, evidence)) => {
                            config.borrow_mut().profile = name;
                            crate::settings::persist(&config, &path);
                            refresh();
                            if !waiting {
                                return;
                            }
                            if let Some(evidence) = evidence {
                                join.set_profile_match(evidence);
                            }
                            tracing::debug!(target: "launch", "browser account matched; launching saved profile");
                            if window.activate_action("win.launch", None).is_err() {
                                join.banner.set_title(&tr("Roblox link waiting — press Play to join"));
                                window.present();
                            }
                        }
                        None if waiting => {
                            tracing::info!(target: "launch", "browser account routing needs a profile choice");
                            join.banner.set_title(&tr("Roblox link waiting — choose a profile and press Play"));
                            window.present();
                        }
                        None => {}
                    }
                }))
            }
        }
    }

    /// Hold a link for the next launch and show nothing, for a game started
    /// from the command line where the profile was named (ADR-058).
    pub fn queue_quietly(&self, url: String) {
        self.join.queue(url);
    }

    /// Bring the launcher forward, for a second invocation carrying nothing.
    pub fn present(&self) {
        self.window.present();
    }
}

/// What a lookup found.
pub(super) enum Found {
    /// A profile to launch, with what it is checked by.
    Profile(String, Option<ProfileMatch>),
    /// An account to ask about.
    Account(Offer),
}

impl From<Resolved> for Found {
    fn from(resolved: Resolved) -> Self {
        match resolved {
            Resolved::Match(profile_match) => profile_match.into(),
            Resolved::SignIn(offer) => Found::Account(offer),
        }
    }
}

impl From<ProfileMatch> for Found {
    fn from(profile_match: ProfileMatch) -> Self {
        Found::Profile(profile_match.name().to_string(), Some(profile_match))
    }
}

#[cfg(test)]
impl From<&str> for Found {
    fn from(name: &str) -> Self {
        Found::Profile(name.to_string(), None)
    }
}

#[cfg(test)]
#[path = "browser_join_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "browser_visibility_tests.rs"]
mod visibility_tests;

#[cfg(test)]
#[path = "browser_sign_in_tests.rs"]
mod sign_in_tests;
