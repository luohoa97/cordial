//! The games played before: a shelf along the bottom of the launcher's page, and
//! for a small window one row with the last of them.
//!
//! Both are made here, because both show the same games, and `others.rs` has what the
//! layouts chosen in Settings show of them. `landing` says which there is room for.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cordial_shell::i18n::{fill, tr, trn};
use cordial_shell::play_history::{self, Played};
use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::gtk::{gdk, gio, glib, pango};
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use crate::game_search::{self, Details};
use crate::landing::{glyph, Glyph};
use crate::shell_config::LauncherLayout;
use crate::shortcut::Shortcut;

mod menu;
mod others;

pub use others::CSS as OTHERS_CSS;
use others::{Others, Told};

const MOST: usize = 8;
/// How old what Roblox says about the games gets before it is asked again, and how
/// often to look whether it is.
const FRESH: Duration = Duration::from_secs(5 * 60);
const LOOK: Duration = Duration::from_secs(12);

/// A game's picture on the shelf, and in a row.
const WIDE: (i32, i32) = (250, 141);
/// The sizes to ask Roblox for, less than twice as wide as they are shown, or they
/// would look rough.
const SMALL_PICTURE: (u32, u32) = (480, 270);
const LARGE_PICTURE: (u32, u32) = (768, 432);
const SQUARE: i32 = 46;
/// Around a card's content, so that the pointer on it shows as more than its picture.
const PADDING: i32 = 9;

/// The cards' left edge is the pictures' and not the buttons', and the free space
/// under them is where the scroll bar goes.
pub const CSS: &str = "
.landing-shelf { color: @sidebar_fg_color; background: @sidebar_bg_color; border-top: 1px solid alpha(@window_fg_color, .1); }
.landing-shelf, .landing-last { transition: opacity 180ms 90ms; }
.landing.open .landing-shelf, .landing.open .landing-last { opacity: 0; transition: opacity 80ms; }
.landing-shelf-title { font-size: 9.75pt; font-weight: 700; margin: 18px 56px 3px; }
.landing-cards { padding: 0 47px 15px; }
.landing button.landing-card { font-size: 9.75pt; font-weight: 400; padding: 9px; border-radius: 12px; }
.landing-card-art { border-radius: 10px; background: alpha(@window_fg_color, .1); }
.landing-card-badge { font-size: 8.5pt; font-weight: 600; margin: 8px; padding: 2px 9px; border-radius: 99px;
    color: white; background: alpha(black, .7); font-feature-settings: \"tnum\"; }
.landing-card-name { font-size: 12pt; font-weight: 800; margin-top: 7px; }
.landing-last label.title { font-weight: 700; }
.landing-last-art { border-radius: 6px; background: alpha(@window_fg_color, .1); }
.landing-last-go { padding: 9px; border-radius: 99px; background: alpha(@window_fg_color, .1); }
";

/// Room for a picture, which fills it whatever shape the picture has.
pub fn frame(width: i32, height: i32) -> (gtk::Overlay, gtk::Picture) {
    let picture = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::Cover)
        .accessible_role(gtk::AccessibleRole::Presentation)
        .build();
    // The picture over it asks for no room of its own.
    let room = gtk::Box::builder().width_request(width).height_request(height).build();
    let frame = gtk::Overlay::builder()
        .child(&room)
        .halign(gtk::Align::Center)
        .valign(gtk::Align::Center)
        .overflow(gtk::Overflow::Hidden)
        .build();
    frame.add_overlay(&picture);
    (frame, picture)
}

/// Let the wheel move `row` in `view`, by `one` card a step. GTK does it only with
/// Shift held, which nobody would guess.
fn scroll_sideways(row: &gtk::Box, view: &gtk::ScrolledWindow, one: f64) {
    let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
    let (at, weak) = (view.hadjustment(), row.downgrade());
    wheel.connect_scroll(move |wheel, _, by| {
        let Some(row) = weak.upgrade().filter(|_| at.upper() > at.page_size()) else {
            return glib::Propagation::Proceed;
        };
        let one = if wheel.unit() == gdk::ScrollUnit::Wheel { one } else { 1.0 };
        let way = if row.direction() == gtk::TextDirection::Rtl { -one } else { one };
        at.set_value(at.value() + way * by);
        glib::Propagation::Stop
    });
    row.add_controller(wheel);
}

/// What a card is built from once. The rest of a game is only text on it.
fn identity(game: &Played) -> (u64, u64, &str) {
    (game.universe, game.place, &game.creator)
}

struct Card {
    button: gtk::Button,
    art: gtk::Picture,
    name: gtk::Label,
    stats: gtk::Label,
    /// On the picture, and only when there is something to say.
    playing: gtk::Label,
    updated: gtk::Label,
    game: Played,
}

/// The row for a small window.
struct Last {
    list: gtk::ListBox,
    row: adw::ActionRow,
    art: gtk::Picture,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Shelf {
        pub(super) cards: RefCell<Vec<Card>>,
        /// What the cards are in.
        pub(super) row: gtk::Box,
        pub(super) last: OnceCell<Last>,
        /// By universe, so a finished session does not ask for them all again.
        pub(super) pictures: RefCell<HashMap<u64, gdk::Texture>>,
        /// Which of the sizes those have, and the square ones the other layouts show.
        pub(super) size: Cell<(u32, u32)>,
        pub(super) squares: RefCell<HashMap<u64, gdk::Texture>>,
        pub(super) others: OnceCell<Others>,
        pub(super) layout: Cell<LauncherLayout>,
        /// The game chosen in the sidebar, by universe. The last one played until then.
        pub(super) chosen: Cell<Option<u64>>,
        pub(super) on_choice: OnceCell<Box<dyn Fn()>>,
        /// What Roblox last said about the games, by universe.
        pub(super) now: RefCell<HashMap<u64, Details>>,
        /// When it was last asked, and about which.
        pub(super) asked: RefCell<Option<(Instant, Vec<u64>)>>,
        /// The profile the cards are of.
        pub(super) profile_dir: RefCell<PathBuf>,
        /// The menu of a game, while it is open.
        pub(super) menu: glib::WeakRef<gtk::PopoverMenu>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Shelf {
        const NAME: &'static str = "CordialPlayedShelf";
        type Type = super::Shelf;
        type ParentType = gtk::Box;

        fn class_init(class: &mut Self::Class) {
            class.set_accessible_role(gtk::AccessibleRole::Group);
        }
    }

    impl ObjectImpl for Shelf {}
    impl WidgetImpl for Shelf {
        /// The window can close with the menu open.
        fn unroot(&self) {
            self.obj().close_menu();
            self.parent_unroot();
        }

        /// GTK 4.24 takes Tab through a row from left to right also where that is its
        /// end, and right to left it came to the oldest game first.
        fn focus(&self, direction: gtk::DirectionType) -> bool {
            let forward = match direction {
                gtk::DirectionType::TabForward => true,
                gtk::DirectionType::TabBackward => false,
                _ => return self.parent_focus(direction),
            };
            let cards = self.cards.borrow();
            let next = match cards.iter().position(|card| card.button.is_focus()) {
                Some(i) => i.checked_add_signed(if forward { 1 } else { -1 }),
                None => Some(if forward { 0 } else { cards.len().saturating_sub(1) }),
            };
            let next = next.and_then(|i| cards.get(i)).map(|card| card.button.clone());
            drop(cards);
            next.is_some_and(|next| next.grab_focus())
        }
    }
    impl BoxImpl for Shelf {}
}

glib::wrapper! {
    pub struct Shelf(ObjectSubclass<imp::Shelf>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl Shelf {
    pub fn new() -> Shelf {
        let shelf: Shelf = glib::Object::builder().property("orientation", gtk::Orientation::Vertical).build();
        shelf.add_css_class("landing-shelf");
        shelf.update_property(&[gtk::accessible::Property::Label(&tr("Games you played"))]);
        let title = gtk::Label::builder()
            .label(tr("Jump back in"))
            .xalign(0.0)
            .css_classes(["landing-shelf-title", "dim-label"])
            .build();
        let row = &shelf.imp().row;
        row.add_css_class("landing-cards");
        let cards = gtk::ScrolledWindow::builder()
            .child(row)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .build();
        shelf.append(&title);
        shelf.append(&cards);

        scroll_sideways(row, &cards, f64::from(WIDE.0 + 2 * PADDING));

        let (frame, art) = frame(SQUARE, SQUARE);
        frame.add_css_class("landing-last-art");
        frame.set_margin_top(PADDING);
        frame.set_margin_bottom(PADDING);
        let go = glyph(Glyph::Play);
        go.add_css_class("landing-last-go");
        let row =
            adw::ActionRow::builder().activatable(true).use_markup(false).title_lines(1).subtitle_lines(1).build();
        row.add_prefix(&frame);
        row.add_suffix(&go);
        let weak = shelf.downgrade();
        row.connect_activated(move |_| {
            if let Some(shelf) = weak.upgrade() {
                shelf.join(0);
            }
        });
        shelf.offer_game_menu(&row, 0);
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list", "landing-last"])
            .build();
        list.update_property(&[gtk::accessible::Property::Label(&tr("Last game you played"))]);
        list.append(&row);
        let _ = shelf.imp().last.set(Last { list, row, art });
        let _ = shelf.imp().others.set(Others::new());

        let weak = shelf.downgrade();
        glib::timeout_add_local(LOOK, move || {
            let Some(shelf) = weak.upgrade() else { return glib::ControlFlow::Break };
            let window = shelf.root().and_downcast::<gtk::Window>();
            if window.is_some_and(|window| window.is_active() && !window.is_suspended()) {
                shelf.refresh();
            }
            glib::ControlFlow::Continue
        });
        shelf
    }

    fn last(&self) -> &Last {
        self.imp().last.get().expect("set before new() returns")
    }

    /// The row with the last game, for a window without room for the shelf.
    pub fn row(&self) -> &gtk::ListBox {
        &self.last().list
    }

    /// The widgets of the chosen layout, for the page to place.
    pub fn others(&self) -> &Others {
        self.imp().others.get().expect("set before new() returns")
    }

    /// `then` is called when somebody chooses a game in the sidebar.
    pub fn connect_choice(&self, then: impl Fn() + 'static) {
        let _ = self.imp().on_choice.set(Box::new(then));
    }

    /// What [`Shelf::set_layout`] was last given.
    pub fn layout(&self) -> LauncherLayout {
        self.imp().layout.get()
    }

    /// Show the games for this layout from now on.
    pub fn set_layout(&self, layout: LauncherLayout) {
        if self.imp().layout.replace(layout) == layout {
            return;
        }
        self.build_others();
        // It may want them larger, or square.
        self.fetch_pictures(self.universes());
    }

    fn build_others(&self) {
        let imp = self.imp();
        let games = imp.cards.borrow().len();
        let (choose, join) = (self.downgrade(), self.downgrade());
        // Its widgets are made anew, and the one with the focus goes with the old.
        let focused = has_focus_inside(&self.others().view);
        self.close_menu();
        self.others().build(
            imp.layout.get(),
            games,
            move |which| {
                if let Some(shelf) = choose.upgrade() {
                    shelf.choose(which);
                }
            },
            move |which| {
                if let Some(shelf) = join.upgrade() {
                    shelf.join(which);
                }
            },
        );
        for (of, widget) in self.others().widgets() {
            self.offer_game_menu(&widget, of);
        }
        self.others().select(self.chosen());
        self.show_now();
        self.show_pictures();
        if focused {
            self.others().view.child_focus(gtk::DirectionType::TabForward);
        }
    }

    /// Which game Play is for, in the layouts where it is for one.
    pub fn chosen(&self) -> usize {
        // Everywhere else it is the last one, whatever was chosen before.
        let sidebar = self.imp().layout.get() == LauncherLayout::Sidebar;
        let chosen = self.imp().chosen.get().filter(|_| sidebar);
        self.imp().cards.borrow().iter().position(|card| Some(card.game.universe) == chosen).unwrap_or(0)
    }

    fn choose(&self, which: usize) {
        // Also said when the list is made.
        if which == self.chosen() {
            return;
        }
        let universe = self.imp().cards.borrow().get(which).map(|card| card.game.universe);
        self.imp().chosen.set(universe);
        self.show_now();
        self.show_pictures();
        if let Some(then) = self.imp().on_choice.get() {
            then();
        }
    }

    /// Join the chosen game.
    pub fn join_chosen(&self) {
        self.join(self.chosen());
    }

    /// The chosen game's wide picture.
    pub fn chosen_picture(&self) -> Option<gdk::Texture> {
        let universe = self.imp().cards.borrow().get(self.chosen())?.game.universe;
        self.picture(universe)
    }

    pub fn is_empty(&self) -> bool {
        self.imp().cards.borrow().is_empty()
    }

    /// Focus the last game played, on the shelf.
    pub fn focus_first(&self) -> bool {
        // Not with the cards borrowed: whoever is told of the focus may want them.
        let first = self.imp().cards.borrow().first().map(|card| card.button.clone());
        first.is_some_and(|first| first.grab_focus())
    }

    /// Where joining `game` goes: its first place, when Roblox has said. The
    /// macOS client's history has the place that was joined, which may be one
    /// Roblox only lets a teleport into.
    pub fn place(&self, game: &Played) -> u64 {
        self.imp().now.borrow().get(&game.universe).and_then(|details| details.root_place).unwrap_or(game.place)
    }

    fn join(&self, i: usize) {
        let place = self.imp().cards.borrow().get(i).map(|card| self.place(&card.game).to_string());
        if let Some(place) = place {
            // `win.join` reads it like a pasted place ID.
            let _ = self.activate_action("win.join", Some(&place.to_variant()));
        }
    }

    /// Show the last few of `games`. `profile_dir` decides whether Roblox may be
    /// asked for their pictures.
    pub fn show(&self, games: &[Played], profile_dir: &Path) {
        let imp = self.imp();
        let games = &games[..games.len().min(MOST)];
        // A client saves every minute. Only the numbers change then, and the card
        // under somebody's pointer must not become another one for that.
        let same = *imp.profile_dir.borrow() == *profile_dir
            && imp.cards.borrow().iter().map(|card| identity(&card.game)).eq(games.iter().map(identity));
        if same {
            for (card, game) in imp.cards.borrow_mut().iter_mut().zip(games) {
                card.game.clone_from(game);
            }
            return self.show_now();
        }
        // A game chosen on one profile is not chosen on another that played it too.
        if *imp.profile_dir.borrow() != *profile_dir {
            imp.chosen.set(None);
        }
        let focused = has_focus_inside(self);
        self.close_menu();
        for card in imp.cards.take() {
            imp.row.remove(&card.button);
        }
        let cards: Vec<Card> = games.iter().enumerate().map(|(i, game)| self.card(i, game)).collect();
        for card in &cards {
            imp.row.append(&card.button);
        }
        let first = cards.first().map(|card| card.button.clone());
        imp.cards.replace(cards);
        if focused {
            self.focus_first();
        }
        // The one just played is the first now, wherever they were scrolled to.
        if let (Some(first), Some(view)) = (first, imp.row.parent().and_downcast::<gtk::Viewport>()) {
            view.scroll_to(&first, None);
        }
        imp.profile_dir.replace(profile_dir.to_owned());
        self.build_others();
        self.refresh();
    }

    fn universes(&self) -> Vec<u64> {
        self.imp().cards.borrow().iter().map(|card| card.game.universe).collect()
    }

    /// Ask Roblox about the games, unless it was asked about these a moment ago.
    fn refresh(&self) {
        let universes = self.universes();
        let fresh = self.imp().asked.borrow().as_ref().is_some_and(|(at, about)| {
            at.elapsed() < FRESH && universes.iter().all(|universe| about.contains(universe))
        });
        if fresh || universes.is_empty() {
            return;
        }
        self.imp().asked.replace(Some((Instant::now(), universes.clone())));
        self.fetch_pictures(universes.clone());
        let (weak, dir) = (self.downgrade(), self.imp().profile_dir.borrow().clone());
        glib::spawn_future_local(async move {
            let answer = gio::spawn_blocking(move || game_search::details_for(&universes, &dir)).await;
            let Some(shelf) = weak.upgrade() else { return };
            match answer.ok().flatten() {
                Some(details) => shelf.imp().now.borrow_mut().extend(details),
                // An old number of players is wrong, an old name is not.
                None => shelf.imp().now.borrow_mut().values_mut().for_each(|details| details.playing = None),
            }
            shelf.show_now();
        });
    }

    /// The pictures that are not here yet, from the last start and then from Roblox.
    fn fetch_pictures(&self, universes: Vec<u64>) {
        // Also how the page starts, before it has a profile's folder to look in.
        if universes.is_empty() {
            return;
        }
        let layout = self.imp().layout.get();
        let large = self.scale_factor() > 1 || layout == LauncherLayout::Sidebar;
        let size = if large { LARGE_PICTURE } else { SMALL_PICTURE };
        let another = self.imp().size.replace(size) != size;
        let missing = |size| !universes.iter().all(|universe| self.sized(size).borrow().contains_key(universe));
        if another || missing(size) {
            self.fetch_sized(universes.clone(), size);
        }
        if layout != LauncherLayout::Shelf && missing(game_search::SQUARE) {
            self.fetch_sized(universes, game_search::SQUARE);
        }
    }

    /// Where the pictures of this size are.
    fn sized(&self, size: (u32, u32)) -> &RefCell<HashMap<u64, gdk::Texture>> {
        if size == game_search::SQUARE {
            &self.imp().squares
        } else {
            &self.imp().pictures
        }
    }

    fn fetch_sized(&self, universes: Vec<u64>, size: (u32, u32)) {
        let (weak, profile_dir) = (self.downgrade(), self.imp().profile_dir.borrow().clone());
        // In a folder of their own, because whatever is in it in another size is deleted.
        let folder = move |profile_dir: &Path| {
            let dir = play_history::icons_dir(profile_dir);
            if size == game_search::SQUARE {
                dir.join("square")
            } else {
                dir
            }
        };
        let dir = folder(&profile_dir);
        glib::spawn_future_local(async move {
            let from = dir.clone();
            let kept = gio::spawn_blocking(move || game_search::kept_pictures(&universes, size, &from)).await;
            let Ok((kept, ask)) = kept else { return };
            let Some(shelf) = weak.upgrade() else { return };
            shelf.sized(size).borrow_mut().extend(kept);
            shelf.show_pictures();
            drop(shelf);
            let found = gio::spawn_blocking(move || game_search::pictures_for(&ask, size, &profile_dir)).await;
            let (Ok(found), Some(shelf)) = (found, weak.upgrade()) else { return };
            // Not for a game that was cleared from the history meanwhile.
            let shown = shelf.universes();
            let same = folder(&shelf.imp().profile_dir.borrow()) == dir;
            for (universe, (picture, file)) in found {
                if same && shown.contains(&universe) {
                    game_search::keep_picture(universe, size, &file, &dir);
                }
                shelf.sized(size).borrow_mut().insert(universe, picture);
            }
            shelf.show_pictures();
        });
    }

    /// The game's name now, or when it was last played.
    pub fn name(&self, game: &Played) -> String {
        let now = self.imp().now.borrow();
        match now.get(&game.universe).map(|details| &details.name).filter(|name| !name.is_empty()) {
            Some(name) => name.clone(),
            None if game.name.is_empty() => fill(&tr("Place {id}"), &[("id", &game.place)]),
            None => game.name.clone(),
        }
    }

    /// The game's picture, if it is on a card.
    pub fn picture(&self, universe: u64) -> Option<gdk::Texture> {
        self.imp().pictures.borrow().get(&universe).cloned()
    }

    /// Everything about the games that Roblox or the calendar can change.
    fn show_now(&self) {
        let chosen = self.chosen();
        let (cards, now) = (self.imp().cards.borrow(), self.imp().now.borrow());
        for (i, card) in cards.iter().enumerate() {
            let details = now.get(&card.game.universe);
            let (title, days) = (self.name(&card.game), days_since(card.game.last_played));
            let stats = in_short(&card.game, days);
            card.name.set_label(&title);
            card.stats.set_label(&stats);
            let players = details.and_then(|details| details.playing);
            let playing = players.map(playing);
            card.playing.set_label(playing.as_deref().unwrap_or_default());
            card.playing.set_visible(playing.is_some());
            let updated = details.and_then(|details| updated_since(&card.game, details));
            card.updated.set_visible(updated.is_some());

            let mut known = known(&card.game, days);
            known.extend(players.map(|n| fill(&tr("{n} playing now"), &[("n", &game_search::grouped(n))])));
            known.extend(updated.map(|on| fill(&tr("Updated {date}, after you last played"), &[("date", &on)])));
            let made_by = Some(card.game.creator.as_str()).filter(|creator| !creator.is_empty());
            let tooltip: Vec<&str> =
                [title.as_str()].into_iter().chain(made_by).chain(known.iter().map(String::as_str)).collect();
            let tooltip = tooltip.join("\n");
            card.button.set_tooltip_text(Some(&tooltip));
            card.button.update_property(&[
                gtk::accessible::Property::Label(&fill(
                    &tr("Join {game}, {i} of {n}"),
                    &[("game", &title), ("i", &(i + 1)), ("n", &cards.len())],
                )),
                gtk::accessible::Property::Description(&known.join(", ")),
            ]);
            self.others().tell(
                i,
                i == chosen,
                &Told {
                    name: title.clone(),
                    creator: card.game.creator.clone(),
                    playing: card.playing.label().into(),
                    time: time_of(&card.game),
                    ago: days.map(ago).unwrap_or_default(),
                    ran: ran(&card.game),
                    tooltip: tooltip.clone(),
                },
            );
            if i == 0 {
                let row = &self.last().row;
                row.set_title(&title);
                row.set_subtitle(&dotted(made_by.into_iter().chain([stats.as_str()])));
                row.set_tooltip_text(Some(&tooltip));
            }
        }
    }

    fn show_pictures(&self) {
        let chosen = self.chosen();
        let (pictures, squares) = (self.imp().pictures.borrow(), self.imp().squares.borrow());
        for (i, card) in self.imp().cards.borrow().iter().enumerate() {
            let picture = pictures.get(&card.game.universe);
            card.art.set_paintable(picture);
            self.others().show_picture(i, i == chosen, squares.get(&card.game.universe), picture);
            if i == 0 {
                self.last().art.set_paintable(picture);
            }
        }
        // The page paints one behind everything.
        if let Some(page) = self.parent() {
            page.queue_draw();
        }
    }

    fn card(&self, i: usize, game: &Played) -> Card {
        let label = |class: &str| {
            // Asks for no width of its own, so the picture alone sets the card's.
            gtk::Label::builder()
                .xalign(0.0)
                .max_width_chars(1)
                .ellipsize(pango::EllipsizeMode::End)
                .css_classes([class])
                .build()
        };
        let badge = |text: &str, valign| {
            gtk::Label::builder()
                .label(text)
                .visible(false)
                .halign(gtk::Align::Start)
                .valign(valign)
                .css_classes(["landing-card-badge"])
                .build()
        };
        let (playing, updated) = (badge("", gtk::Align::End), badge(&tr("Updated"), gtk::Align::Start));
        let (frame, art) = frame(WIDE.0, WIDE.1);
        frame.add_css_class("landing-card-art");
        frame.add_overlay(&playing);
        frame.add_overlay(&updated);
        let (name, stats) = (label("landing-card-name"), label("dim-label"));
        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&frame);
        content.append(&name);
        content.append(&stats);
        let button = gtk::Button::builder().child(&content).css_classes(["flat", "landing-card"]).build();
        let weak = self.downgrade();
        button.connect_clicked(move |_| {
            if let Some(shelf) = weak.upgrade() {
                shelf.join(i);
            }
        });
        self.offer_game_menu(&button, i);
        Card { button, art, name, stats, playing, updated, game: game.clone() }
    }

    /// The bar is open over them, so they must not be clicked, focused or read.
    pub fn put_away(&self, away: bool) {
        // The sidebar stays beside the bar, and choosing a game there closes it.
        let list = Some(self.others().view.upcast_ref::<gtk::Widget>());
        let list = list.filter(|_| !away || self.imp().layout.get() != LauncherLayout::Sidebar);
        for widget in [self.upcast_ref(), self.row().upcast_ref()].into_iter().chain(list) {
            widget.set_can_target(!away);
            widget.set_can_focus(!away);
            widget.update_state(&[gtk::accessible::State::Hidden(away)]);
        }
        // Its words fade out in every layout. It never takes a click or the focus.
        self.others().about.update_state(&[gtk::accessible::State::Hidden(away)]);
    }
}

pub fn has_focus_inside(widget: &impl IsA<gtk::Widget>) -> bool {
    let focus = widget.root().and_then(|root| root.focus());
    focus.is_some_and(|focus| focus.is_ancestor(widget))
}

pub fn playing(players: u64) -> String {
    fill(&tr("{n} playing"), &[("n", &game_search::grouped(players))])
}

/// The day Roblox dates the game's last update, if that is after the last
/// session. What it counts as one is not documented, so no more is said of it.
fn updated_since(game: &Played, details: &Details) -> Option<String> {
    let played = i64::try_from(game.last_played).ok().filter(|&played| played > 0)?;
    let updated = details.updated.filter(|&updated| updated > played)?;
    Some(glib::DateTime::from_unix_local(updated).ok()?.format("%-d %b %Y").ok()?.into())
}

/// Midnights since `then`, in the user's own time zone.
fn days_since(then: u64) -> Option<i32> {
    let then = i64::try_from(then).ok().filter(|&then| then > 0)?;
    let midnight = |at: glib::DateTime| glib::DateTime::from_local(at.year(), at.month(), at.day_of_month(), 0, 0, 0.0);
    let then = midnight(glib::DateTime::from_unix_local(then).ok()?).ok()?;
    let today = midnight(glib::DateTime::now_local().ok()?).ok()?;
    // Rounded, because a day is 23 or 25 hours long twice a year.
    Some((today.difference(&then).as_seconds() as f64 / 86_400.0).round().max(0.0) as i32)
}

fn ago(days: i32) -> String {
    let (n, text) = match days {
        ..=0 => return tr("today"),
        1 => return tr("yesterday"),
        2..=13 => (days, trn("{n} day ago", "{n} days ago", days as u64)),
        14..=59 => (days / 7, trn("{n} week ago", "{n} weeks ago", days as u64 / 7)),
        60..=729 => (days / 30, trn("{n} month ago", "{n} months ago", days as u64 / 30)),
        _ => (days / 365, trn("{n} year ago", "{n} years ago", days as u64 / 365)),
    };
    fill(&text, &[("n", &n)])
}

fn dotted<'a>(parts: impl Iterator<Item = &'a str>) -> String {
    parts.filter(|part| !part.is_empty()).collect::<Vec<_>>().join("  ·  ")
}

/// The line under a game. [`known`] is all of it, for the tooltip and a screen
/// reader.
fn in_short(game: &Played, days: Option<i32>) -> String {
    dotted([time_of(game), days.map(ago).unwrap_or_default()].iter().map(String::as_str))
}

fn time_of(game: &Played) -> String {
    if game.seconds > 0 {
        play_history::time_played(game.seconds)
    } else {
        String::new()
    }
}

/// How the last session ran, as far as that is known.
fn ran(game: &Played) -> String {
    let ping = game.ping_ms.map(|ms| fill(&tr("{ms} ms"), &[("ms", &ms)]));
    let fps = game.fps.map(|fps| fill(&tr("{fps} FPS"), &[("fps", &fps)]));
    dotted([ping, fps].iter().flatten().map(String::as_str))
}

/// The time played in every session together, then where the last one was and how
/// it ran. What is not known is left out.
fn known(game: &Played, days: Option<i32>) -> Vec<String> {
    let played =
        (game.seconds > 0).then(|| fill(&tr("Played {time}"), &[("time", &play_history::time_played(game.seconds))]));
    let fps = game.fps.map(|fps| fill(&tr("{fps} FPS"), &[("fps", &fps)]));
    [
        [played, days.map(ago)],
        [game.server.clone(), game.ping_ms.map(|ms| fill(&tr("about {ms} ms"), &[("ms", &ms)]))],
        [fps, game.low_fps.map(|fps| fill(&tr("1% lows {fps}"), &[("fps", &fps)]))],
    ]
    .into_iter()
    .map(|parts| parts.into_iter().flatten().collect::<Vec<_>>().join("  ·  "))
    .filter(|line| !line.is_empty())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a GTK display; run alone with isolated XDG directories"]
    fn a_save_changes_the_cards_and_does_not_replace_them() {
        use cordial_shell::network::{save, Mode, NetworkConfig};
        adw::init().unwrap();
        // Two profiles whose check fails, so nothing is asked for.
        let dirs = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let refuses = NetworkConfig { mode: Mode::VpnRequired, check: vec!["false".into()] };
        dirs.iter().for_each(|dir| save(dir.path(), &refuses).unwrap());
        let games = |seconds| {
            [3, 1, 2].map(|universe| Played {
                universe,
                place: universe,
                seconds,
                creator: "Somebody".into(),
                ..Default::default()
            })
        };
        let shelf = Shelf::new();
        let button = || shelf.imp().cards.borrow()[1].button.clone();
        let row = || (shelf.last().row.title().to_string(), shelf.last().row.subtitle().unwrap().to_string());
        shelf.show(&games(3600), dirs[0].path());
        let before = button();
        assert_eq!(row(), ("Place 3".into(), "Somebody  ·  1 h".into()));
        shelf.show(&games(7200), dirs[0].path());
        assert_eq!((button(), shelf.imp().cards.borrow()[1].stats.text().as_str()), (before.clone(), "2 h"));
        assert_eq!(row().1, "Somebody  ·  2 h");
        // Another profile has its own, also when it played the same games.
        shelf.show(&games(7200), dirs[1].path());
        assert_ne!(button(), before);
        shelf.show(&[], dirs[1].path());
        assert!(shelf.is_empty() && shelf.imp().row.first_child().is_none());
    }

    #[test]
    #[ignore = "requires a GTK display; run alone with isolated XDG directories"]
    fn a_new_order_leaves_the_focus_on_the_games_in_the_other_layouts() {
        use cordial_shell::network::{save, Mode, NetworkConfig};
        adw::init().unwrap();
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), &NetworkConfig { mode: Mode::VpnRequired, check: vec!["false".into()] }).unwrap();
        let games = |order: [u64; 3]| order.map(|universe| Played { universe, place: universe, ..Default::default() });
        for layout in [LauncherLayout::Sidebar, LauncherLayout::Backdrop, LauncherLayout::PlayerCard] {
            let shelf = Shelf::new();
            shelf.set_layout(layout);
            shelf.show(&games([1, 2, 3]), dir.path());
            let view = &shelf.others().view;
            let window = gtk::Window::builder().child(view).build();
            window.present();
            while !view.is_mapped() || view.width() == 0 {
                glib::MainContext::default().iteration(true);
            }
            assert!(view.child_focus(gtk::DirectionType::TabForward) && has_focus_inside(view), "{layout:?}");
            shelf.show(&games([2, 1, 3]), dir.path());
            assert!(has_focus_inside(view), "{layout:?}");
            window.destroy();
        }
    }

    #[test]
    #[ignore = "requires a GTK display; run alone with isolated XDG directories"]
    fn another_profile_starts_with_its_own_last_game_chosen() {
        use cordial_shell::network::{save, Mode, NetworkConfig};
        adw::init().unwrap();
        let dirs = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let refuses = NetworkConfig { mode: Mode::VpnRequired, check: vec!["false".into()] };
        dirs.iter().for_each(|dir| save(dir.path(), &refuses).unwrap());
        let games = [1, 2].map(|universe| Played { universe, place: universe, ..Default::default() });
        let shelf = Shelf::new();
        shelf.set_layout(LauncherLayout::Sidebar);
        shelf.show(&games, dirs[0].path());
        shelf.choose(1);
        shelf.show(&games, dirs[0].path());
        assert_eq!(shelf.chosen(), 1);
        shelf.show(&games, dirs[1].path());
        assert_eq!(shelf.chosen(), 0);
    }

    #[test]
    #[ignore = "requires a GTK display; run alone with isolated XDG directories"]
    fn tab_goes_from_the_last_game_to_the_oldest_in_either_direction() {
        use cordial_shell::network::{save, Mode, NetworkConfig};
        adw::init().unwrap();
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), &NetworkConfig { mode: Mode::VpnRequired, check: vec!["false".into()] }).unwrap();
        for direction in [gtk::TextDirection::Ltr, gtk::TextDirection::Rtl] {
            gtk::Widget::set_default_direction(direction);
            let shelf = Shelf::new();
            shelf.show(&[1, 2, 3].map(|universe| Played { universe, ..Default::default() }), dir.path());
            let window = gtk::Window::builder().child(&shelf).build();
            window.present();
            while !shelf.is_mapped() || shelf.width() == 0 {
                glib::MainContext::default().iteration(true);
            }
            let at = || shelf.imp().cards.borrow().iter().position(|card| card.button.is_focus());
            gtk::prelude::GtkWindowExt::set_focus(&window, gtk::Widget::NONE);
            let mut order = Vec::new();
            for step in [[gtk::DirectionType::TabForward; 4], [gtk::DirectionType::TabBackward; 4]].concat() {
                order.push(shelf.child_focus(step).then(at).flatten());
            }
            let expected = [Some(0), Some(1), Some(2), None, Some(1), Some(0), None, None];
            assert_eq!(order, expected, "{direction:?}");
            window.destroy();
        }
    }

    #[test]
    #[ignore = "requires a GTK display; run alone with isolated XDG directories"]
    fn joining_a_game_goes_to_its_first_place_once_roblox_has_said_which() {
        use cordial_shell::network::{save, Mode, NetworkConfig};
        adw::init().unwrap();
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), &NetworkConfig { mode: Mode::VpnRequired, check: vec!["false".into()] }).unwrap();
        let shelf = Shelf::new();
        let joined = std::rc::Rc::new(RefCell::new(Vec::new()));
        let join = gio::SimpleAction::new("join", Some(glib::VariantTy::STRING));
        let into = joined.clone();
        join.connect_activate(move |_, place| into.borrow_mut().push(place.unwrap().get::<String>().unwrap()));
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&join);
        shelf.insert_action_group("win", Some(&actions));
        shelf.show(&[Played { universe: 1, place: 111, ..Default::default() }], dir.path());
        shelf.join_chosen();
        shelf.imp().now.borrow_mut().insert(1, Details { root_place: Some(100), ..Default::default() });
        shelf.join_chosen();
        assert_eq!(*joined.borrow(), ["111", "100"]);
    }

    #[test]
    #[ignore = "requires a GTK display; run alone with isolated XDG directories"]
    fn every_game_has_its_menu_by_pointer_and_by_key() {
        use cordial_shell::network::{save, Mode, NetworkConfig};
        adw::init().unwrap();
        let dir = tempfile::tempdir().unwrap();
        save(dir.path(), &NetworkConfig { mode: Mode::VpnRequired, check: vec!["false".into()] }).unwrap();
        let games = |order: [u64; 2]| order.map(|universe| Played { universe, place: universe, ..Default::default() });
        games([2, 1]).into_iter().for_each(|game| play_history::add(dir.path(), game).unwrap());
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            let until = Instant::now() + Duration::from_secs(5);
            while !done() && Instant::now() < until {
                glib::MainContext::default().iteration(false);
            }
            assert!(done(), "waited 5 s for {what}");
        };
        for layout in
            [LauncherLayout::Shelf, LauncherLayout::Sidebar, LauncherLayout::Backdrop, LauncherLayout::PlayerCard]
        {
            let shelf = Shelf::new();
            shelf.set_layout(layout);
            shelf.show(&games([1, 2]), dir.path());
            let page = gtk::Box::new(gtk::Orientation::Vertical, 0);
            page.append(&shelf);
            page.append(shelf.row());
            page.append(&shelf.others().view);
            let window = adw::Window::builder().content(&page).default_width(900).default_height(900).build();
            window.present();
            wait("the window", &|| shelf.is_mapped() && shelf.width() > 0);

            let row = shelf.last().row.clone().upcast::<gtk::Widget>();
            let cards = shelf.imp().cards.borrow().iter().map(|card| card.button.clone().upcast()).collect::<Vec<_>>();
            let shown = cards.into_iter().enumerate().chain([(0, row)]).chain(shelf.others().widgets());
            for (of, widget) in shown.collect::<Vec<_>>() {
                let controllers = widget.observe_controllers();
                let all = || controllers.iter::<glib::Object>().flatten();
                let mut clicks = all().filter_map(|it| it.downcast::<gtk::GestureClick>().ok());
                let click = clicks.find(|it| it.button() == gdk::BUTTON_SECONDARY).unwrap();
                let keys = all().find_map(|it| it.downcast::<gtk::ShortcutController>().ok()).unwrap();
                let keys = keys.item(0).and_downcast::<gtk::Shortcut>().unwrap();
                assert_eq!(keys.trigger().unwrap().to_str(), "<Shift>F10|Menu");
                let by_key = || {
                    let done = keys.action().unwrap().activate(gtk::ShortcutActionFlags::empty(), &widget, None);
                    assert!(done);
                };
                let by_pointer = || click.emit_by_name::<()>("pressed", &[&1, &5.0, &5.0]);
                for open in [&by_key as &dyn Fn(), &by_pointer] {
                    open();
                    let menu = shelf.imp().menu.upgrade().unwrap();
                    wait(&format!("the menu of game {of} in {layout:?}"), &|| menu.is_mapped());
                    assert_eq!(menu.parent().as_ref(), Some(&widget), "{layout:?}");
                    menu.activate_action("game.copy", None).unwrap();
                    let copied = glib::MainContext::default().block_on(shelf.clipboard().read_text_future());
                    assert_eq!(copied.unwrap().unwrap(), format!("https://www.roblox.com/games/{}", of + 1));
                    menu.popdown();
                    wait("the closed menu to go", &|| menu.parent().is_none());
                }
            }

            // One that is open goes with the widget it is on.
            let first = || shelf.imp().cards.borrow()[0].button.clone();
            shelf.open_menu(first().upcast_ref(), games([1, 2])[0].clone(), None);
            let menu = shelf.imp().menu.upgrade().unwrap();
            shelf.show(&games([2, 1]), dir.path());
            assert!(menu.parent().is_none());

            if layout == LauncherLayout::Shelf {
                shelf.open_menu(first().upcast_ref(), games([2, 1])[0].clone(), None);
                let menu = shelf.imp().menu.upgrade().unwrap();
                menu.activate_action("game.remove", None).unwrap();
                let dialog = window.visible_dialog().and_downcast::<adw::AlertDialog>().unwrap();
                assert_eq!(dialog.heading().unwrap(), "Remove Place 2 from history?");
                assert_eq!(play_history::load(dir.path()).unwrap().len(), 2, "not before it is confirmed");
                dialog.emit_by_name_with_details::<()>("response", glib::Quark::from_str("remove"), &[&"remove"]);
                wait("the removal", &|| play_history::load(dir.path()).unwrap().len() == 1);
                assert_eq!(play_history::load(dir.path()).unwrap()[0].universe, 1);
            }
            // And with the window.
            shelf.open_menu(first().upcast_ref(), games([2, 1])[0].clone(), None);
            let menu = shelf.imp().menu.upgrade().unwrap();
            window.destroy();
            drop(window);
            assert!(menu.parent().is_none());
        }
    }

    #[test]
    fn a_card_leaves_out_what_is_not_known() {
        let game = Played { seconds: 9000, ping_ms: Some(16), fps: Some(60), low_fps: Some(55), ..Default::default() };
        assert_eq!(known(&game, Some(1)), ["Played 2 h 30 min  ·  yesterday", "about 16 ms", "60 FPS  ·  1% lows 55"]);
        assert!(known(&Played::default(), None).is_empty());
        assert_eq!(in_short(&game, Some(1)), "2 h 30 min  ·  yesterday");
        assert_eq!([in_short(&game, None), in_short(&Played::default(), None)], ["2 h 30 min", ""]);
    }

    #[test]
    fn an_update_counts_only_after_the_last_session() {
        let game = Played { last_played: 1_000_000, ..Default::default() };
        let updated = |at| updated_since(&game, &Details { updated: at, ..Default::default() });
        assert_eq!([updated(None), updated(Some(999_999)), updated(Some(1_000_000))], [None, None, None]);
        assert!(updated(Some(1_000_001)).is_some_and(|on| on.ends_with("1970")));
        assert_eq!(updated_since(&Played::default(), &Details { updated: Some(9), ..Default::default() }), None);
    }

    #[test]
    fn days_are_counted_in_words() {
        let shown = [0, 1, 2, 13, 14, 59, 60, 729, 730].map(ago);
        let expected = [
            "today",
            "yesterday",
            "2 days ago",
            "13 days ago",
            "2 weeks ago",
            "8 weeks ago",
            "2 months ago",
            "24 months ago",
            "2 years ago",
        ];
        assert_eq!(shown, expected);
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
        assert_eq!([days_since(now), days_since(now - 3 * 86_400), days_since(0)], [Some(0), Some(3), None]);
    }
}
