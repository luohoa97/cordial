//! Who is signed in: the name, the picture and the 3D character.

use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use cordial_shell::branding::{self, Brand};
use cordial_shell::i18n::{fill, tr, trn};
use cordial_shell::play_history::{self, Played};
use cordial_shell::{character, profile};
use libadwaita::gtk::{gdk, gio, glib};
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use super::Page;
use crate::game_search::{self, Asker};
use crate::shell_config::LauncherLayout;
use crate::sleigh::{self, Sleigh};
use crate::{avatar_3d, browser_account};

impl Page {
    /// The player's own character on the logo: in Frostbite's sleigh, which is empty
    /// until there is one, or on the everyday logo. Everything stays flat where 3D is
    /// not wanted, and then nobody is on the everyday logo.
    pub(super) fn show_player(&self) {
        let imp = self.imp();
        let in_sleigh = branding::current() == Brand::Frostbite;
        let saving = imp.power.get().is_some_and(|power| power.is_power_saver_enabled());
        let moves = self.settings().is_gtk_enable_animations() && !saving;
        self.parts().snow.set_visible(in_sleigh && moves);
        let solid = self.config().borrow().logo_3d && moves;
        let character = &self.parts().character;
        // Frostbite's needs nobody signed in: nobody sits on it.
        if in_sleigh && !solid {
            character.clear();
        } else if in_sleigh && !character.get_visible() && character.can_draw() {
            character.show_logo();
        }
        let layout = self.chosen_layout();
        let stands = layout != LauncherLayout::Shelf;
        let dir = (in_sleigh || solid || stands).then(|| profile::dir(&self.config().borrow().profile).ok()).flatten();
        let asked = dir.map(|dir| (dir, solid, layout));
        if imp.player_of.replace(asked.clone()) == asked {
            return;
        }
        if !in_sleigh {
            character.clear();
        }
        self.parts().rider.clear();
        self.parts().figure.clear();
        self.parts().stand_in.set_paintable(gdk::Paintable::NONE);
        if asked.is_none() {
            return;
        }
        imp.user.set(None);
        if layout == LauncherLayout::PlayerCard {
            self.show_name();
        }
        if !in_sleigh {
            // First, because asking for the character takes the login.
            if !solid || !character.can_draw() {
                return if stands {
                    self.show_picture()
                };
            }
            return self.load_player(avatar_3d::load, move |page, avatar| {
                let Some(avatar) = avatar.map(Rc::new) else {
                    return if stands {
                        page.show_picture()
                    };
                };
                if stands {
                    page.stand(&avatar);
                }
                page.parts().character.show_avatar(avatar);
            });
        }
        match Sleigh::new() {
            Ok(sleigh) => imp.sleigh.replace(Some(sleigh)),
            Err(e) => return tracing::debug!(target: "window", "could not draw the sleigh: {e}"),
        };
        self.queue_draw();
        // The logo's view has looked at the driver already, and asking for the
        // character takes the login.
        if !solid || character.has_failed() || self.parts().rider.has_failed() {
            return self.show_picture();
        }
        self.load_player(avatar_3d::load, move |page, avatar| {
            let rider = &page.parts().rider;
            match avatar.filter(|_| !rider.has_failed()).map(Rc::new) {
                Some(avatar) => {
                    if stands {
                        page.stand(&avatar);
                    }
                    rider.show_avatar(avatar);
                }
                None => page.show_picture(),
            }
        });
    }

    /// The character by itself, for the other layouts. The logo has it as well, for a
    /// window made smaller.
    fn stand(&self, avatar: &Rc<character::Avatar>) {
        let figure = &self.parts().figure;
        figure.show_avatar(avatar.clone());
        if figure.has_failed() {
            self.show_picture();
        }
    }

    /// Roblox's picture of the player in the sleigh, or standing in the other layouts,
    /// where 3D does not work.
    pub(super) fn show_picture(&self) {
        self.load_player(sleigh::rider, |page, picture| {
            if page.chosen_layout() != LauncherLayout::Shelf && !page.parts().figure.is_visible() {
                page.parts().stand_in.set_paintable(picture.as_ref());
            }
            if let Some(sleigh) = page.imp().sleigh.borrow_mut().as_mut() {
                sleigh.rider = picture;
            }
            page.queue_draw();
        });
    }

    /// Who is signed in, on the player card.
    fn show_name(&self) {
        self.parts().who_name.set_text("");
        self.load_player(
            |dir, user| Some(game_search::player_name(dir, user)),
            |page, name| {
                let name = match name {
                    None => tr("Not signed in"),
                    // Without an answer, what the player calls the profile.
                    Some(name) => name.unwrap_or_else(|| page.config().borrow().profile.clone()),
                };
                page.parts().who_name.set_text(&name);
            },
        );
    }

    /// `load` in a worker for whoever is signed in on the profile in `player_of`,
    /// then `show` with what it found, if anything.
    fn load_player<T: Send + 'static>(
        &self,
        load: fn(&Path, u64) -> Option<T>,
        show: impl FnOnce(&Page, Option<T>) + 'static,
    ) {
        let Some(asked) = self.imp().player_of.borrow().clone() else { return };
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let dir = asked.0.clone();
            let found =
                gio::spawn_blocking(move || for_the_same(|| browser_account::user(&dir), |user| load(&dir, user)));
            let found = found.await.ok().flatten();
            // Another profile may have been chosen since, or the switch turned off.
            if let Some(page) = weak.upgrade().filter(|page| page.imp().player_of.borrow().as_ref() == Some(&asked)) {
                if let Some((user, _)) = found {
                    page.imp().user.set(Some(user));
                }
                show(&page, found.map(|(_, found)| found));
            }
        });
    }

    /// The chosen profile, to search for. The one before it is cancelled.
    pub(super) fn asker(&self) -> Option<Arc<Asker>> {
        let dir = profile::dir(&self.config().borrow().profile).ok()?;
        let mut asker = self.imp().asker.borrow_mut();
        if asker.as_ref().is_none_or(|asker| asker.dir != dir)
            && let Some(old) = asker.replace(Arc::new(Asker::new(dir)))
        {
            old.cancel();
        }
        asker.clone()
    }

    /// Show another character if there is one now, or none after signing out.
    /// Both only happen in a game, so this is called when one has closed.
    pub fn look_again(&self) {
        if self.imp().player_of.borrow().is_none() {
            return;
        }
        let Ok(dir) = profile::dir(&self.config().borrow().profile) else { return };
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let Ok(user) = gio::spawn_blocking(move || browser_account::user(&dir)).await else { return };
            if let Some(page) = weak.upgrade().filter(|page| page.imp().user.get() != user) {
                page.imp().player_of.take();
                page.describe();
            }
        });
    }
}

/// What `load` finds for who `user` says is signed in. Loading can take a while and
/// [`Page::look_again`] cannot take away what is not there yet, so it is done again
/// if that is somebody else afterwards, and there is nothing if it is nobody.
pub(super) fn for_the_same<T>(user: impl Fn() -> Option<u64>, load: impl Fn(u64) -> Option<T>) -> Option<(u64, T)> {
    let mut asked = user()?;
    loop {
        let found = load(asked);
        let now = user()?;
        if now == asked {
            return Some((asked, found?));
        }
        asked = now;
    }
}

/// The time in every game together, and how many there were.
pub(super) fn all_played(games: &[Played]) -> String {
    let seconds = games.iter().map(|game| game.seconds).fold(0, u64::saturating_add);
    match games.len() {
        0 => tr("No games played yet"),
        n => {
            let text = trn("{time} played  ·  {n} game", "{time} played  ·  {n} games", n as u64);
            fill(&text, &[("time", &play_history::time_played(seconds)), ("n", &n)])
        }
    }
}
