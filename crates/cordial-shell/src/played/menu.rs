//! The menu of a game played: put it in the desktop's application menu, copy its
//! link, or take it out of the history.
//!
//! A right click, a long press, Shift+F10 or the Menu key opens it.

use super::*;
use crate::settings::{offer_destructive, plain_toast};

/// What an item of the menu does with its game.
type Act = fn(&Shelf, &Played);

/// How large the picture is where the game has none, which is then Cordial's own.
const LOGO: i32 = 256;

/// The game's page on roblox.com, which Join reads too.
fn link(place: u64) -> String {
    format!("https://www.roblox.com/games/{place}")
}

impl Shelf {
    /// Open the menu of game `i` from `on`, which shows that game.
    pub(super) fn offer_game_menu(&self, on: &impl IsA<gtk::Widget>, i: usize) {
        on.as_ref().update_property(&[gtk::accessible::Property::HasPopup(true)]);
        self.offer_menu(on, move |_| Some(i));
    }

    /// Open the menu of whichever game `which` says from `on`, if any.
    pub fn offer_menu(&self, on: &impl IsA<gtk::Widget>, which: impl Fn(&Shelf) -> Option<usize> + 'static) {
        let (shelf, widget) = (self.downgrade(), on.as_ref().downgrade());
        let open = std::rc::Rc::new(move |at: Option<(f64, f64)>| {
            let (Some(shelf), Some(widget)) = (shelf.upgrade(), widget.upgrade()) else { return false };
            let game = which(&shelf).and_then(|i| shelf.imp().cards.borrow().get(i).map(|card| card.game.clone()));
            game.map(|game| shelf.open_menu(&widget, game, at)).is_some()
        });

        let click = gtk::GestureClick::builder().button(gdk::BUTTON_SECONDARY).build();
        let then = open.clone();
        click.connect_pressed(move |click, _, x, y| {
            if then(Some((x, y))) {
                click.set_state(gtk::EventSequenceState::Claimed);
            }
        });
        on.add_controller(click);

        let press = gtk::GestureLongPress::builder().touch_only(true).build();
        let then = open.clone();
        press.connect_pressed(move |press, x, y| {
            if then(Some((x, y))) {
                // Or lifting the finger joins the game.
                press.set_state(gtk::EventSequenceState::Claimed);
            }
        });
        on.add_controller(press);

        let keys = gtk::ShortcutController::new();
        keys.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("<Shift>F10|Menu"),
            Some(gtk::CallbackAction::new(move |_, _| open(None).into())),
        ));
        on.add_controller(keys);
    }

    /// The menu is of the game it was opened for, also when another one takes the
    /// place on the shelf meanwhile.
    pub(super) fn open_menu(&self, on: &gtk::Widget, game: Played, at: Option<(f64, f64)>) {
        self.close_menu();
        let model = gio::Menu::new();
        model.append(Some(&tr("_Add to App Menu")), Some("game.add"));
        model.append(Some(&tr("_Copy Link")), Some("game.copy"));
        let last = gio::Menu::new();
        last.append(Some(&tr("_Remove from History…")), Some("game.remove"));
        model.append_section(None, &last);

        let actions = gio::SimpleActionGroup::new();
        let does: [(&str, Act); 3] =
            [("add", Shelf::add_to_app_menu), ("copy", Shelf::copy_link), ("remove", Shelf::ask_to_remove)];
        for (name, act) in does {
            let action = gio::SimpleAction::new(name, None);
            let (weak, game) = (self.downgrade(), game.clone());
            action.connect_activate(move |_, _| {
                if let Some(shelf) = weak.upgrade() {
                    act(&shelf, &game);
                }
            });
            actions.add_action(&action);
        }

        let menu = gtk::PopoverMenu::from_model(Some(&model));
        menu.insert_action_group("game", Some(&actions));
        menu.set_parent(on);
        if let Some((x, y)) = at {
            menu.set_has_arrow(false);
            menu.set_halign(gtk::Align::Start);
            menu.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        }
        menu.connect_closed(|menu| {
            // What was chosen is only activated after this.
            let menu = menu.clone();
            glib::idle_add_local_once(move || {
                if menu.parent().is_some() {
                    menu.unparent();
                }
            });
        });
        self.imp().menu.set(Some(&menu));
        menu.popup();
    }

    /// Before the widget it is on goes, which GTK does not do by itself.
    pub(super) fn close_menu(&self) {
        if let Some(menu) = self.imp().menu.upgrade().filter(|menu| menu.parent().is_some()) {
            menu.unparent();
        }
    }

    fn say(&self, what: &str) {
        if let Some(toasts) = self.ancestor(adw::ToastOverlay::static_type()).and_downcast::<adw::ToastOverlay>() {
            toasts.add_toast(plain_toast(what));
        }
    }

    fn copy_link(&self, game: &Played) {
        self.clipboard().set_text(&link(self.place(game)));
        self.say(&tr("Link copied"));
    }

    fn add_to_app_menu(&self, game: &Played) {
        let dir = self.imp().profile_dir.borrow().clone();
        let Some(profile) = dir.file_name().map(|name| name.to_string_lossy().into_owned()) else { return };
        let shortcut = Shortcut { profile, place: self.place(game), name: self.name(game) };
        let (universe, name) = (game.universe, shortcut.name.clone());
        let square = self.imp().squares.borrow().get(&universe).cloned();
        let weak = self.downgrade();
        glib::spawn_future_local(async move {
            let added = gio::spawn_blocking(move || {
                let size = game_search::SQUARE;
                let ask = || game_search::pictures_for(&[universe], size, &dir).remove(&universe).map(|(it, _)| it);
                // The portal refuses one that is not square.
                let picture = square.or_else(ask).filter(|it| it.width() == it.height());
                let picture = picture.or_else(|| crate::landing::logo_texture(LOGO).ok());
                let picture = picture.ok_or("there is no picture for it")?;
                shortcut.add(&picture.save_to_png_bytes())
            });
            let added = added.await.unwrap_or_else(|_| Err("adding it crashed".into()));
            let Some(shelf) = weak.upgrade() else { return };
            match added {
                Ok(true) => shelf.say(&fill(&tr("{game} is now in the app menu"), &[("game", &name)])),
                // Cancelled in the portal's dialog.
                Ok(false) => {}
                Err(why) => {
                    // The file's name has the game's place in it, so log reports get the cause (ADR-101).
                    let cause = cordial_host_core::cause::of(&why);
                    tracing::warn!(target: "window", "could not add a game to the app menu ({cause})");
                    tracing::warn!(target: "dialog", "could not add a game to the app menu: {why}");
                    shelf.say(&fill(&tr("Not added: {why}"), &[("why", &why)]));
                }
            }
        });
    }

    fn ask_to_remove(&self, game: &Played) {
        let dialog = adw::AlertDialog::builder()
            .heading(fill(&tr("Remove {game} from history?"), &[("game", &self.name(game))]))
            .body(tr("Your time in it on this profile and how it ran are deleted. This cannot be undone."))
            .build();
        offer_destructive(&dialog, "remove", &tr("Remove"));
        // Settings, which shares that, is not translated.
        dialog.set_response_label("cancel", &tr("Cancel"));
        let (weak, universe) = (self.downgrade(), game.universe);
        let dir = self.imp().profile_dir.borrow().clone();
        dialog.connect_response(Some("remove"), move |_, _| {
            let (weak, dir) = (weak.clone(), dir.clone());
            glib::spawn_future_local(async move {
                // The page watches the file, so the game leaves the shelf by itself.
                let removed = gio::spawn_blocking(move || play_history::remove(&dir, universe)).await;
                if let (Ok(Err(e)), Some(shelf)) = (removed, weak.upgrade()) {
                    shelf.say(&fill(&tr("Not removed: {why}"), &[("why", &e)]));
                }
            });
        });
        dialog.present(Some(self));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_copied_link_is_one_that_join_reads() {
        assert_eq!(crate::deep_link::from_pasted(&link(1818)).unwrap().place_id, Some(1818));
    }
}
