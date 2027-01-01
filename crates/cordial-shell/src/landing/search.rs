//! The Join box: searching for games, the results and what is chosen in them.

use std::future::Future;
use std::time::Duration;

use cordial_shell::i18n::{fill, tr, trn};
use cordial_shell::play_history;
use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::gtk::{gdk, gio, glib};
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use super::parts::{dim, row_content, short};
use super::style::{glyph, Glyph};
use super::Page;
use crate::deep_link::{self, Pasted};
use crate::game_search::{self, Failed, Game};
use crate::played;

/// The most played games above what the search finds.
const MOST_PLAYED: usize = 3;

/// How long the typing has to pause before the search is asked. Roblox takes four
/// searches a second and refuses the rest, and 200 ms was five.
const PAUSE: Duration = Duration::from_millis(300);

impl Page {
    pub(super) fn typed(&self) {
        let p = self.parts();
        let edit = self.imp().edit.get() + 1;
        self.imp().edit.set(edit);
        let text = p.entry.text();
        let text = text.trim();
        p.go_label.set_text(&if text.is_empty() { tr("Play") } else { tr("Join") });
        self.end_text_before_button();
        if text.is_empty() {
            self.clear_rows();
        } else if let Ok(pasted) = deep_link::from_pasted(text) {
            let (name, about) = describe_join(text, &pasted);
            self.clear_rows();
            let content = row_content(Some(glyph(Glyph::Link).upcast()), &name, &dim(&about), None);
            self.add_row(&p.rows, &content, Some(text.to_owned()), name);
            self.select(Some(0));
        } else if is_link(text) {
            self.say(&tr("Not searched: this looks like a link or a code. Paste a whole game link or a place ID"));
        } else {
            // What the last search found stays, dimmed, until this one answers.
            // Played games that match are there at once, on top.
            let played = self.played(text);
            if played.is_empty() {
                p.rows.add_css_class("waiting");
                self.select(None);
            } else {
                let old = self.imp().games.take();
                self.show_games(&played, None);
                let old = old
                    .into_iter()
                    .filter(|old| old.unavailable.is_none() && played.iter().all(|game| game.universe != old.universe));
                let old: Vec<Game> = old.take(game_search::MOST - played.len()).collect();
                old.iter().for_each(|game| self.add_game(&p.rows, game, false));
                self.imp().games.borrow_mut().extend(old);
            }
            let (weak, query) = (self.downgrade(), text.to_owned());
            // The pause is there to send fewer searches, and this one sends none.
            let pause = if game_search::is_kept(text) { Duration::ZERO } else { PAUSE };
            glib::timeout_add_local_once(pause, move || {
                if let Some(page) = weak.upgrade().filter(|page| page.imp().edit.get() == edit) {
                    page.search(query, edit);
                }
            });
        }
        self.show_whether_it_goes();
    }

    /// Ask Roblox for `query`, and again for what the first answer leaves out.
    fn search(&self, query: String, edit: u64) {
        let Some(asker) = self.asker() else { return };
        let weak = self.downgrade();
        let current = move || weak.upgrade().filter(|page| page.imp().edit.get() == edit);
        glib::spawn_future_local(async move {
            let (query, chosen, wanted) = (&query, &asker, &current);
            let ask = || async move {
                loop {
                    let (query, asker) = (query.clone(), chosen.clone());
                    let answer = gio::spawn_blocking(move || game_search::search(&query, &asker)).await;
                    let answer = answer.unwrap_or(Err(Failed::NoAnswer));
                    if answer != Err(Failed::Checking) {
                        return answer;
                    }
                    glib::timeout_future(PAUSE).await;
                    if wanted().is_none() {
                        return answer;
                    }
                }
            };
            let answer = patiently(ask, glib::timeout_future, || current().is_some()).await;
            let Some(page) = current() else { return };
            let (played, selected) = (page.played(query), page.selected());
            let games = match answer {
                Ok(games) => game_search::merge(played, games),
                Err(failed) => {
                    page.show_games(&played, selected.as_deref());
                    return page.note(&match failed {
                        Failed::Vpn => tr("This profile's VPN check did not pass, so nothing was searched"),
                        Failed::Busy(_) | Failed::Checking | Failed::NoAnswer => {
                            tr("Roblox's search did not answer. A game link or place ID still works")
                        }
                    });
                }
            };
            if games.is_empty() {
                return page.say(&tr("No games found"));
            }
            page.show_games(&games, selected.as_deref());
            let weak = glib::SendWeakRef::from(page.downgrade());
            gio::spawn_blocking(move || {
                game_search::decorate(games, &asker, |games| {
                    let weak = weak.clone();
                    glib::idle_add_once(move || {
                        if let Some(page) = weak.upgrade().filter(|page| page.imp().edit.get() == edit) {
                            page.complete(&games);
                        }
                    });
                })
            });
        });
    }

    /// The games played on this profile that `query` could mean, the last one
    /// first. Nothing is asked for them.
    pub(super) fn played(&self, query: &str) -> Vec<Game> {
        let cards = &self.parts().played;
        let history = self.imp().history.borrow();
        let named = history.iter().map(|played| (played, cards.name(played)));
        named
            .filter(|(_, name)| game_search::matches(query, name))
            .map(|(played, name)| Game {
                universe: played.universe,
                place: cards.place(played),
                name,
                creator: played.creator.clone(),
                icon: cards.picture(played.universe),
                ..Default::default()
            })
            .take(MOST_PLAYED)
            .collect()
    }

    /// What joining the selected row gives `win.join`.
    pub(super) fn selected(&self) -> Option<String> {
        let imp = self.imp();
        imp.selected.get().and_then(|i| imp.found.borrow().get(i).map(|(_, join, _)| join.clone()))
    }

    /// The row that joins `selected` stays selected, wherever it is now.
    pub(super) fn show_games(&self, games: &[Game], selected: Option<&str>) {
        self.clear_rows();
        let (others, playable): (Vec<_>, Vec<_>) = games.iter().partition(|game| game.unavailable.is_some());
        let rows = &self.parts().rows;
        playable.iter().for_each(|game| self.add_game(rows, game, true));
        if !others.is_empty() {
            rows.append(&self.unavailable(&others));
        }
        self.imp().games.replace(games.to_vec());
        let kept = playable.iter().position(|game| Some(game.place.to_string().as_str()) == selected);
        self.select((!playable.is_empty()).then_some(kept.unwrap_or(0)));
        self.show_whether_it_goes();
    }

    /// The rows of [`Self::show_games`] again, each time with more creators and
    /// icons. In the same buttons: a click while they were replaced was lost, about
    /// one in 18.
    pub(super) fn complete(&self, games: &[Game]) {
        for (row, game) in self.imp().shown.borrow().iter().zip(games) {
            row.set_child(Some(&self.about_game(game)));
        }
        self.imp().games.replace(games.to_vec());
    }

    /// The games that cannot be played, folded away until somebody wonders where
    /// one is.
    fn unavailable(&self, games: &[&Game]) -> gtk::Expander {
        let list = gtk::Box::builder().orientation(gtk::Orientation::Vertical).margin_top(4).build();
        games.iter().for_each(|game| self.add_game(&list, game, false));
        let more = gtk::Expander::builder()
            .label(fill(&trn("{n} not available", "{n} not available", games.len() as u64), &[("n", &games.len())]))
            .child(&list)
            .css_classes(["landing-more"])
            .build();
        // It only knows Space, and Return would join the selected game.
        let keys = gtk::ShortcutController::new();
        keys.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Return|KP_Enter"),
            gtk::ShortcutAction::parse_string("activate"),
        ));
        more.add_controller(keys);
        more
    }

    /// `current` is whether it is for what is typed now. If not, it is only there
    /// to be looked at.
    fn add_game(&self, into: &gtk::Box, game: &Game, current: bool) {
        self.add_row(into, &self.about_game(game), current.then(|| game.place.to_string()), game.name.clone());
    }

    pub(super) fn about_game(&self, game: &Game) -> gtk::Box {
        let icon = game.icon.as_ref().map(|icon| {
            // A played game has its picture from the shelf, which is wide.
            let (frame, picture) = played::frame(44, 44);
            picture.set_paintable(Some(icon));
            frame.upcast()
        });
        let about = gtk::Box::builder().spacing(5).css_classes(["landing-dim"]).build();
        if !game.creator.is_empty() {
            about.append(&short(&game.creator));
        }
        if game.verified {
            let badge = glyph(Glyph::Verified);
            badge.set_content_width(12);
            badge.set_content_height(12);
            badge.set_accessible_role(gtk::AccessibleRole::Img);
            badge.update_property(&[gtk::accessible::Property::Label(&tr("Verified"))]);
            about.append(&badge);
        }
        if let Some(liked) = game.liked {
            let dot = if game.creator.is_empty() { "" } else { "·  " };
            about.append(&short(&format!(
                "{dot}{}",
                fill(&tr("{percent} liked"), &[("percent", &format!("{liked}%"))])
            )));
        }
        if let Some(seconds) = self.seconds_played(game.universe) {
            let dot = if about.first_child().is_none() { "" } else { "·  " };
            let played = fill(&tr("{time} played"), &[("time", &play_history::time_played(seconds))]);
            about.append(&short(&format!("{dot}{played}")));
        }
        let side = game.unavailable.map(tr).or_else(|| game.players.map(played::playing));
        row_content(icon, &game.name, &about, side.as_deref())
    }

    fn seconds_played(&self, universe: u64) -> Option<u64> {
        self.imp().history.borrow().iter().find(|game| game.universe == universe).map(|game| game.seconds)
    }

    /// One line where the rows would be.
    fn say(&self, what: &str) {
        self.clear_rows();
        self.note(what);
    }

    /// The same under the rows that are there.
    pub(super) fn note(&self, what: &str) {
        let note = dim(what);
        note.set_wrap(true);
        note.set_margin_start(10);
        note.set_margin_top(12);
        self.parts().rows.append(&note);
        // After the name of the row Return joins, if there is one.
        let imp = self.imp();
        let name = imp.selected.get().and_then(|i| imp.found.borrow().get(i).map(|(.., name)| name.clone()));
        let what = name.map_or(what.to_owned(), |name| format!("{name}. {what}"));
        self.parts().entry.update_property(&[gtk::accessible::Property::Description(&what)]);
        self.show_whether_it_goes();
    }

    pub(super) fn clear_rows(&self) {
        let p = self.parts();
        self.select(None);
        self.imp().found.borrow_mut().clear();
        self.imp().games.take();
        self.imp().shown.take();
        p.rows.remove_css_class("waiting");
        while let Some(old) = p.rows.first_child() {
            p.rows.remove(&old);
        }
    }

    /// `join` is what the row hands `win.join`. Without it nothing can be done
    /// with the row.
    pub(super) fn add_row(&self, into: &gtk::Box, content: &gtk::Box, join: Option<String>, name: String) {
        let row = gtk::Button::builder().child(content).css_classes(["flat"]).sensitive(join.is_some()).build();
        into.append(&row);
        self.imp().shown.borrow_mut().push(row.clone());
        let Some(join) = join else { return };
        let at = self.imp().found.borrow().len();
        let weak = self.downgrade();
        row.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.select(Some(at));
                page.go();
            }
        });
        // Only a pointer that moves takes the selection. GTK makes up a motion
        // event after every layout, so rows that appeared under a resting pointer,
        // or got their icons there, would take it too. Those events have no time.
        let motion = gtk::EventControllerMotion::new();
        let weak = self.downgrade();
        motion.connect_motion(move |motion, _, _| {
            if motion.current_event_time() == 0 {
                return;
            }
            if let Some(page) = weak.upgrade().filter(|page| page.imp().selected.get().is_some_and(|i| i != at)) {
                page.select(Some(at));
            }
        });
        row.add_controller(motion);
        self.imp().found.borrow_mut().push((row, join, name));
    }

    /// Mark the row Return joins. Focus stays in the entry, so its description
    /// says which one it is: GTK 4.24 does not pass the relation on to a screen
    /// reader.
    fn select(&self, which: Option<usize>) {
        let p = self.parts();
        self.imp().selected.set(which);
        p.entry.reset_relation(gtk::AccessibleRelation::ActiveDescendant);
        p.entry.reset_property(gtk::AccessibleProperty::Description);
        for (i, (row, _, name)) in self.imp().found.borrow().iter().enumerate() {
            if Some(i) != which {
                row.remove_css_class("selected");
                continue;
            }
            row.add_css_class("selected");
            p.entry.update_relation(&[gtk::accessible::Relation::ActiveDescendant(row.upcast_ref())]);
            p.entry.update_property(&[gtk::accessible::Property::Description(name)]);
            if let Some(view) = p.result.child().and_downcast::<gtk::Viewport>() {
                view.scroll_to(row, None);
            }
        }
    }

    fn select_next(&self, down: bool) {
        let Some(last) = self.imp().found.borrow().len().checked_sub(1) else { return };
        let Some(now) = self.imp().selected.get() else { return };
        self.select(Some(if down { (now + 1).min(last) } else { now.saturating_sub(1) }));
        self.parts().entry.grab_focus_without_selecting();
    }

    /// Dim the button while pressing it would do nothing. Not `set_sensitive`,
    /// which would take its focus at every pause in typing.
    fn show_whether_it_goes(&self) {
        let p = self.parts();
        let typed = p.entry.text();
        let idle = !typed.trim().is_empty() && self.imp().selected.get().is_none() && !is_link(&typed);
        if idle {
            p.go.add_css_class("idle");
        } else {
            p.go.remove_css_class("idle");
        }
        p.go.update_state(&[gtk::accessible::State::Disabled(idle)]);
    }

    /// Typing or pasting anywhere in `window` lands in the bar, and Escape
    /// clears it and then closes it.
    pub fn attach_keys(&self, window: &adw::Window) {
        let keys = gtk::EventControllerKey::new();
        let weak = self.downgrade();
        keys.connect_key_pressed(move |keys, key, _, state| {
            let Some(page) = weak.upgrade() else { return glib::Propagation::Proceed };
            let Some(window) = page.root().and_downcast::<adw::Window>() else { return glib::Propagation::Proceed };
            // Settings and the profile menu are inside this window too, and
            // what is typed there is not for the bar behind them.
            let elsewhere = window.visible_dialog().is_some()
                || GtkWindowExt::focus(&window).is_some_and(|w| w.ancestor(gtk::Popover::static_type()).is_some());
            if elsewhere {
                return glib::Propagation::Proceed;
            }
            let entry = &page.parts().entry;
            if page.imp().open.get() {
                if matches!(key, gdk::Key::Down | gdk::Key::Up) && !page.imp().found.borrow().is_empty() {
                    page.select_next(key == gdk::Key::Down);
                    return glib::Propagation::Stop;
                }
                if key != gdk::Key::Escape {
                    return glib::Propagation::Proceed;
                }
                if entry.text().is_empty() {
                    page.collapse();
                } else {
                    page.expand("");
                }
                return glib::Propagation::Stop;
            }
            let held = state
                & (gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::ALT_MASK
                    | gdk::ModifierType::SUPER_MASK
                    | gdk::ModifierType::META_MASK);
            // Matched the way GTK matches its own shortcuts, so Ctrl+V is still
            // Ctrl+V on a Cyrillic or Greek layout.
            let event = keys.current_event().and_then(|event| event.downcast::<gdk::KeyEvent>().ok());
            let paste = event.is_some_and(|event| {
                event.matches(gdk::Key::v, gdk::ModifierType::CONTROL_MASK) != gdk::KeyMatch::None
            });
            if paste {
                page.expand("");
                entry.emit_paste_clipboard();
                return glib::Propagation::Stop;
            }
            if held.is_empty() && key.to_unicode().is_some_and(|c| !c.is_control() && c != ' ') {
                page.expand("");
                keys.forward(entry);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(keys);
    }
}

/// What `ask` says, asked once more when Roblox has had too many searches and
/// `wanted` is still so after the pause it wants. The rows stay dimmed meanwhile.
pub(super) async fn patiently<A, P>(
    ask: impl Fn() -> A,
    pause: impl FnOnce(Duration) -> P,
    wanted: impl FnOnce() -> bool,
) -> Result<Vec<Game>, Failed>
where
    A: Future<Output = Result<Vec<Game>, Failed>>,
    P: Future<Output = ()>,
{
    let answer = ask().await;
    let Err(Failed::Busy(long)) = answer else { return answer };
    pause(long).await;
    if wanted() {
        ask().await
    } else {
        answer
    }
}

/// Whether `text` is somebody's link rather than a game's name. A link, or what
/// may be a private server code (a long run of digits, or of digits and
/// letters), is never sent to the search.
pub(super) fn is_link(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    let code = |run: &str| run.len() >= 20 && run.bytes().any(|b| b.is_ascii_digit());
    // discord.gg/x, and not 1v1.LOL or 1/2.
    let address = |word: &str| {
        let end = word.split_once('/').and_then(|(host, _)| host.rsplit_once('.'));
        end.is_some_and(|(_, end)| end.len() > 1 && end.bytes().all(|b| b.is_ascii_alphabetic()))
    };
    // "blox.com" for ro.blox.com, which the Roblox app's share links use.
    ["://", "blox.com", "roblox:", "roblox-player:", "www.", "linkcode", "code="].iter().any(|part| text.contains(part))
        || text.len() > 200
        || text.split_whitespace().any(address)
        || text.split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_').any(code)
}

/// What a pasted link is, in two lines. Never the link itself: it may carry a
/// private server's code, which is all it takes to get in.
pub(super) fn describe_join(text: &str, pasted: &Pasted) -> (String, String) {
    let place = |place: u64| fill(&tr("Place {id}"), &[("id", &place)]);
    match (pasted.place_id, pasted.private_server) {
        (Some(id), true) => (place(id), tr("Private server, from your link")),
        (Some(id), false) if text.bytes().all(|b| b.is_ascii_digit()) => (place(id), tr("From its ID")),
        (Some(id), false) => (place(id), tr("From your link")),
        (None, true) => (tr("Private server"), tr("From your link")),
        (None, false) => (tr("Roblox link"), tr("Opens in the game it names")),
    }
}
