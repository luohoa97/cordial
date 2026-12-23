//! The games played before, as a small slideshow on the launcher's page.
//!
//! One card faces the front and its neighbours turn away behind it. The front
//! one joins its game, a neighbour comes to the front. [`slot`] is the whole of
//! the 3D and [`offset`] the whole of the going round; neither knows about GTK.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cordial_shell::play_history::{self, Played};
use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::gtk::{gdk, gio, glib, graphene, gsk, pango};
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use crate::game_search::{self, Details};

const MOST: usize = 8;
const MOTION_MS: u32 = 700;
/// How long a card stays when nobody touches it.
const STAY: Duration = Duration::from_secs(12);
/// How long they stay put after being moved by hand.
const REST: Duration = Duration::from_secs(20);
/// How old what Roblox says about the games gets before it is asked again.
const FRESH: Duration = Duration::from_secs(5 * 60);

pub const CSS: &str = "
.landing-played { transition: opacity 180ms 90ms; }
.landing.open .landing-played { opacity: 0; transition: opacity 80ms; }
.landing button.landing-card { font-size: 9pt; font-weight: 400; padding: 0; border-radius: 20px; color: white;
    background: #2b2b30; box-shadow: 0 8px 22px alpha(black, .32); }
.landing-card-shade { padding: 12px; background: alpha(black, .62); transition: background 150ms; }
.landing button.landing-card:hover .landing-card-shade { background: alpha(black, .52); }
.landing-card-art { border-radius: 12px; background: alpha(white, .08); }
.landing-card-badge { font-size: 8.5pt; font-weight: 600; margin: 7px; padding: 2px 8px; border-radius: 99px;
    background: alpha(black, .66); font-feature-settings: \"tnum\"; }
.landing-card-name { font-size: 13.5pt; font-weight: 800; }
.landing-card-creator { font-size: 10.5pt; opacity: .85; }
.landing-card-stat { opacity: .75; font-feature-settings: \"tnum\"; }
";

/// How far the viewer is from the front card, how much further back a neighbour
/// stands, and how many degrees it is turned.
const EYE: f64 = 900.0;
const DEPTH: f64 = 120.0;
const TURN: f64 = 48.0;

/// Space under the cards for the dots.
const DOTS: i32 = 26;

/// The game's picture, which is most of the card, as on a record sleeve.
const ART: i32 = 190;

/// How far card `i` of `n` is from the front, with `at` in front. Three or more
/// go round, by whichever way is shorter. Two cannot: each is on both sides.
fn offset(i: usize, at: f64, n: usize) -> f64 {
    let (away, n) = (i as f64 - at, n as f64);
    if n < 3.0 {
        away
    } else {
        away - n * (away / n).round()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Slot {
    /// From the middle, before the perspective.
    x: f32,
    depth: f32,
    degrees: f32,
    /// Zero is gone. It gets there before a card has to change sides.
    opacity: f64,
    /// Of what is on the card and not of the card: while two pass each other,
    /// the text of the one behind must not show through.
    content: f64,
}

/// From a neighbour's middle to its outer edge, for cards `w` wide. That edge is
/// the one turned towards the viewer.
fn neighbour_reach(w: f64) -> f64 {
    let (sin, cos) = TURN.to_radians().sin_cos();
    w / 2.0 * cos * EYE / (EYE + DEPTH - w / 2.0 * sin)
}

/// Where a card `away` from the front stands. `spread` is how far a neighbour is
/// to the side.
fn slot(away: f64, spread: f64) -> Slot {
    let near = away.clamp(-1.0, 1.0);
    let beyond = (away.abs() - 1.0).max(0.0);
    Slot {
        x: (near * spread) as f32,
        depth: (near.abs() * DEPTH) as f32,
        degrees: (near * -TURN) as f32,
        opacity: (1.0 - 2.0 * beyond).max(0.0),
        content: 1.0 - 0.5 * near.abs(),
    }
}

/// What a card is built from once. The rest of a game is only text on it.
fn identity(game: &Played) -> (u64, u64, &str) {
    (game.universe, game.place, &game.creator)
}

struct Card {
    button: gtk::Button,
    art: gtk::Image,
    glow: gtk::Picture,
    name: gtk::Label,
    stats: [gtk::Label; 2],
    /// On the picture, and only when there is something to say.
    playing: gtk::Label,
    updated: gtk::Label,
    game: Played,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Slideshow {
        pub(super) cards: RefCell<Vec<Card>>,
        pub(super) motion: OnceCell<adw::TimedAnimation>,
        /// The card in front. A fraction while they move, and with three or more
        /// it keeps counting when they go round.
        pub(super) at: Cell<f64>,
        pub(super) going_to: Cell<f64>,
        /// When it was last moved by hand.
        pub(super) moved: Cell<Option<Instant>>,
        pub(super) away: Cell<bool>,
        /// By universe, so a finished session does not ask for them all again.
        pub(super) icons: RefCell<HashMap<u64, gdk::Texture>>,
        /// What Roblox last said about the games, by universe.
        pub(super) now: RefCell<HashMap<u64, Details>>,
        /// When it was last asked, and about which.
        pub(super) asked: RefCell<Option<(Instant, Vec<u64>)>>,
        /// The profile the cards are of.
        pub(super) profile_dir: RefCell<PathBuf>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Slideshow {
        const NAME: &'static str = "CordialPlayedSlideshow";
        type Type = super::Slideshow;
        type ParentType = gtk::Widget;

        fn class_init(class: &mut Self::Class) {
            class.set_accessible_role(gtk::AccessibleRole::Group);
        }
    }

    impl ObjectImpl for Slideshow {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl Slideshow {
        /// Every card is as big as the biggest, so they line up.
        fn card(&self) -> (i32, i32) {
            let cards = self.cards.borrow();
            let widest = |o, for_size| cards.iter().map(|card| card.button.measure(o, for_size).1).max().unwrap_or(0);
            let w = widest(gtk::Orientation::Horizontal, -1);
            (w, widest(gtk::Orientation::Vertical, w))
        }
    }

    impl WidgetImpl for Slideshow {
        /// At its narrowest a neighbour is still seen on each side.
        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let (w, h) = self.card();
            match orientation {
                gtk::Orientation::Horizontal if self.cards.borrow().len() < 2 => (w, w, -1, -1),
                gtk::Orientation::Horizontal => (w * 11 / 10, w * 2, -1, -1),
                _ => (h + DOTS, h + DOTS, -1, -1),
            }
        }

        fn size_allocate(&self, width: i32, _height: i32, _baseline: i32) {
            let (w, h) = self.card();
            let cards = self.cards.borrow();
            let spread = f64::from(width) / 2.0 - neighbour_reach(f64::from(w));
            let mirror = if self.obj().direction() == gtk::TextDirection::Rtl { -1.0 } else { 1.0 };
            for (i, card) in cards.iter().enumerate() {
                let away = offset(i, self.at.get(), cards.len());
                if !card.button.is_child_visible() {
                    continue;
                }
                let at = slot(away, spread);
                let left = (width - w) as f32 / 2.0;
                let to = if away == 0.0 {
                    // No perspective, which blurs text even when it changes nothing.
                    gsk::Transform::new().translate(&graphene::Point::new(left.round(), 0.0))
                } else {
                    let (half_w, half_h) = (w as f32 / 2.0, h as f32 / 2.0);
                    gsk::Transform::new()
                        .translate(&graphene::Point::new(left + half_w + mirror * at.x, half_h))
                        .perspective(EYE as f32)
                        .translate_3d(&graphene::Point3D::new(0.0, 0.0, -at.depth))
                        .rotate_3d(mirror * at.degrees, &graphene::Vec3::y_axis())
                        .translate(&graphene::Point::new(-half_w, -half_h))
                };
                card.button.allocate(w, h, -1, Some(to));
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            self.parent_snapshot(snapshot);
            let n = self.cards.borrow().len();
            if n < 2 {
                return;
            }
            let (size, gap) = (6.0_f32, 8.0_f32);
            let (width, height) = (self.obj().width() as f32, self.obj().height() as f32);
            let left = (width - n as f32 * (size + gap) + gap) / 2.0;
            let front = self.obj().front();
            for i in 0..n {
                // Right to left, the first dot is the one on the right.
                let place = if self.obj().direction() == gtk::TextDirection::Rtl { n - 1 - i } else { i };
                let dot = graphene::Rect::new(left + place as f32 * (size + gap), height - size, size, size);
                let mut colour = WidgetExt::color(&*self.obj());
                colour.set_alpha(if i == front { 0.85 } else { 0.28 });
                snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(dot, size / 2.0));
                snapshot.append_color(&colour, &dot);
                snapshot.pop();
            }
        }
    }
}

glib::wrapper! {
    pub struct Slideshow(ObjectSubclass<imp::Slideshow>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Slideshow {
    pub fn new() -> Slideshow {
        let show: Slideshow = glib::Object::new();
        show.add_css_class("landing-played");
        show.update_property(&[gtk::accessible::Property::Label("Games you played")]);

        let weak = show.downgrade();
        let target = adw::CallbackAnimationTarget::new(move |at| {
            if let Some(show) = weak.upgrade() {
                show.imp().at.set(at);
                show.arrange();
            }
        });
        let motion = adw::TimedAnimation::new(&show, 0.0, 0.0, MOTION_MS, target);
        motion.set_easing(adw::Easing::EaseOutCubic);
        let _ = show.imp().motion.set(motion);

        let keys = gtk::EventControllerKey::new();
        let weak = show.downgrade();
        keys.connect_key_pressed(move |_, key, _, _| {
            let Some(show) = weak.upgrade() else { return glib::Propagation::Proceed };
            let rtl = show.direction() == gtk::TextDirection::Rtl;
            match key {
                gdk::Key::Right | gdk::Key::KP_Right => show.step(if rtl { -1.0 } else { 1.0 }),
                gdk::Key::Left | gdk::Key::KP_Left => show.step(if rtl { 1.0 } else { -1.0 }),
                _ => return glib::Propagation::Proceed,
            }
            show.imp().moved.set(Some(Instant::now()));
            glib::Propagation::Stop
        });
        show.add_controller(keys);

        // For the cards at the sides, before their buttons see it. A button
        // that is turned away loses the click. INFERRED: GTK finds it there,
        // but the coordinates it then gives the button are outside it.
        let click = gtk::GestureClick::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        let weak = show.downgrade();
        click.connect_pressed(move |click, _, x, y| {
            let side = weak.upgrade().and_then(|show| show.side_card(x, y));
            click.set_state(if side.is_some() {
                gtk::EventSequenceState::Claimed
            } else {
                gtk::EventSequenceState::Denied
            });
        });
        let weak = show.downgrade();
        click.connect_released(move |_, _, x, y| {
            let Some(show) = weak.upgrade() else { return };
            if let Some(by) = show.side_card(x, y) {
                show.imp().moved.set(Some(Instant::now()));
                show.step(by);
            }
        });
        show.add_controller(click);

        let hover = gtk::EventControllerMotion::new();
        show.add_controller(hover.clone());
        let weak = show.downgrade();
        glib::timeout_add_local(STAY, move || {
            let Some(show) = weak.upgrade() else { return glib::ControlFlow::Break };
            let window = show.root().and_downcast::<gtk::Window>().filter(|_| show.is_mapped());
            let Some(window) = window.filter(|window| !window.is_suspended()) else {
                return glib::ControlFlow::Continue;
            };
            if window.is_active() {
                show.refresh();
            } else if crate::live::any_running() {
                // Next to a game or behind it, where every frame counts.
                return glib::ControlFlow::Continue;
            }
            // Never under somebody's pointer or focus, where the card about to
            // be pressed would become another game.
            let busy = hover.contains_pointer() || show.has_focus_inside() || show.imp().away.get();
            let rests = show.imp().moved.get().is_some_and(|at| at.elapsed() < REST);
            if !busy && !rests && show.settings().is_gtk_enable_animations() {
                show.step(1.0);
            }
            glib::ControlFlow::Continue
        });
        show
    }

    pub fn is_empty(&self) -> bool {
        self.imp().cards.borrow().is_empty()
    }

    fn has_focus_inside(&self) -> bool {
        self.root().and_then(|root| root.focus()).is_some_and(|widget| widget.is_ancestor(self))
    }

    fn front(&self) -> usize {
        let n = self.imp().cards.borrow().len().max(1);
        self.imp().going_to.get().rem_euclid(n as f64) as usize
    }

    /// How far the card at a point is from the front, if it is not the front one.
    fn side_card(&self, x: f64, y: f64) -> Option<f64> {
        let at = self.pick(x, y, gtk::PickFlags::DEFAULT)?;
        let cards = self.imp().cards.borrow();
        let i = cards.iter().position(|card| at == card.button || at.is_ancestor(&card.button))?;
        (i != self.front()).then(|| offset(i, self.imp().going_to.get(), cards.len()))
    }

    /// Show the last few of `games`. `profile_dir` decides whether Roblox may be
    /// asked for their icons.
    pub fn show(&self, games: &[Played], profile_dir: &Path) {
        let imp = self.imp();
        let games = &games[..games.len().min(MOST)];
        // A client saves every minute. Only the numbers change then, and the card
        // under somebody's pointer must not become another game for that.
        let same = *imp.profile_dir.borrow() == *profile_dir
            && imp.cards.borrow().iter().map(|card| identity(&card.game)).eq(games.iter().map(identity));
        if same {
            for (card, game) in imp.cards.borrow_mut().iter_mut().zip(games) {
                card.game.clone_from(game);
            }
            return self.show_now();
        }
        let focused = self.has_focus_inside();
        if let Some(motion) = imp.motion.get() {
            motion.pause();
        }
        for card in imp.cards.take() {
            card.button.unparent();
        }
        let cards: Vec<Card> = games.iter().enumerate().map(|(i, game)| self.card(i, game)).collect();
        for card in &cards {
            card.button.set_parent(self);
        }
        imp.cards.replace(cards);
        imp.at.set(0.0);
        imp.going_to.set(0.0);
        self.arrange();
        self.face(focused);
        self.queue_resize();
        imp.profile_dir.replace(profile_dir.to_owned());
        self.show_icons();
        self.show_now();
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
        self.fetch_icons(universes.clone());
        let (weak, dir) = (self.downgrade(), self.imp().profile_dir.borrow().clone());
        glib::spawn_future_local(async move {
            let answer = gio::spawn_blocking(move || game_search::details_for(&universes, &dir)).await;
            let Some(show) = weak.upgrade() else { return };
            match answer.ok().flatten() {
                Some(details) => show.imp().now.borrow_mut().extend(details),
                // An old number of players is wrong, an old name is not.
                None => show.imp().now.borrow_mut().values_mut().for_each(|details| details.playing = None),
            }
            show.show_now();
        });
    }

    /// The icons that are not here yet, from the last start and then from Roblox.
    fn fetch_icons(&self, universes: Vec<u64>) {
        if universes.iter().all(|universe| self.imp().icons.borrow().contains_key(universe)) {
            return;
        }
        let (weak, profile_dir) = (self.downgrade(), self.imp().profile_dir.borrow().clone());
        let dir = play_history::icons_dir(&profile_dir);
        let size = if self.scale_factor() > 1 { 512 } else { 256 };
        glib::spawn_future_local(async move {
            let from = dir.clone();
            let kept = gio::spawn_blocking(move || game_search::kept_icons(&universes, size, &from)).await;
            let Ok((kept, ask)) = kept else { return };
            let Some(show) = weak.upgrade() else { return };
            show.imp().icons.borrow_mut().extend(kept);
            show.show_icons();
            drop(show);
            let found = gio::spawn_blocking(move || game_search::icons_for(&ask, size, &profile_dir)).await;
            let (Ok(found), Some(show)) = (found, weak.upgrade()) else { return };
            // Not for a game that was cleared from the history meanwhile.
            let (shown, same) = (show.universes(), play_history::icons_dir(&show.imp().profile_dir.borrow()) == dir);
            for (universe, (icon, png)) in found {
                if same && shown.contains(&universe) {
                    game_search::keep_icon(universe, size, &png, &dir);
                }
                show.imp().icons.borrow_mut().insert(universe, icon);
            }
            show.show_icons();
        });
    }

    /// The game's name now, or when it was last played.
    pub fn name(&self, game: &Played) -> String {
        let now = self.imp().now.borrow();
        match now.get(&game.universe).map(|details| &details.name).filter(|name| !name.is_empty()) {
            Some(name) => name.clone(),
            None if game.name.is_empty() => format!("Place {}", game.place),
            None => game.name.clone(),
        }
    }

    /// The game's icon, if it is on a card.
    pub fn icon(&self, universe: u64) -> Option<gdk::Texture> {
        self.imp().icons.borrow().get(&universe).cloned()
    }

    /// Everything on the cards that Roblox or the calendar can change.
    fn show_now(&self) {
        let (cards, now) = (self.imp().cards.borrow(), self.imp().now.borrow());
        for (i, card) in cards.iter().enumerate() {
            let details = now.get(&card.game.universe);
            let (title, days) = (self.name(&card.game), days_since(card.game.last_played));
            card.name.set_label(&title);
            for (label, line) in card.stats.iter().zip(in_short(&card.game, days)) {
                label.set_label(&line);
            }
            let playing = details.and_then(|details| details.playing).map(playing);
            card.playing.set_label(playing.as_deref().unwrap_or_default());
            card.playing.set_visible(playing.is_some());
            let updated = details.and_then(|details| updated_since(&card.game, details));
            card.updated.set_visible(updated.is_some());

            let mut known = known(&card.game, days);
            known.extend(playing.map(|playing| format!("{playing} now")));
            known.extend(updated.map(|on| format!("Updated {on}, after you last played")));
            let tooltip: Vec<&str> = std::iter::once(&title).chain(&known).map(String::as_str).collect();
            card.button.set_tooltip_text(Some(&tooltip.join("\n")));
            card.button.update_property(&[
                gtk::accessible::Property::Label(&format!("Join {title}, {} of {}", i + 1, cards.len())),
                gtk::accessible::Property::Description(&known.join(", ")),
            ]);
        }
    }

    fn show_icons(&self) {
        let icons = self.imp().icons.borrow();
        for card in self.imp().cards.borrow().iter() {
            // Not again for the ones that are there: blurring takes a moment.
            let shown = card.art.paintable();
            let icon = icons.get(&card.game.universe).filter(|icon| shown.as_ref() != Some(icon.upcast_ref()));
            if let Some(icon) = icon {
                card.art.set_paintable(Some(icon));
                card.glow.set_paintable(Some(&blurred(icon)));
            }
        }
    }

    fn card(&self, i: usize, game: &Played) -> Card {
        let label = |text: &str, class: &str| {
            // Asks for no width of its own, so the picture alone sets the card's.
            gtk::Label::builder()
                .label(text)
                .max_width_chars(1)
                .ellipsize(pango::EllipsizeMode::End)
                .css_classes([class])
                .build()
        };
        let column = |spacing| gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(spacing).build();
        let art = gtk::Image::builder()
            .pixel_size(ART)
            .width_request(ART)
            .height_request(ART)
            .halign(gtk::Align::Center)
            .overflow(gtk::Overflow::Hidden)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .css_classes(["landing-card-art"])
            .build();
        let badge = |text: &str, valign| {
            gtk::Label::builder()
                .label(text)
                .visible(false)
                .halign(gtk::Align::Start)
                .valign(valign)
                .css_classes(["landing-card-badge"])
                .build()
        };
        let (playing, updated) = (badge("", gtk::Align::End), badge("Updated", gtk::Align::Start));
        let picture = gtk::Overlay::builder().child(&art).halign(gtk::Align::Center).build();
        picture.add_overlay(&playing);
        picture.add_overlay(&updated);
        let name = label("", "landing-card-name");
        let lines = column(0);
        lines.append(&name);
        if !game.creator.is_empty() {
            let creator = label(&game.creator, "landing-card-creator");
            lines.append(&creator);
        }
        let stats = [label("", "landing-card-stat"), label("", "landing-card-stat")];
        let below = column(1);
        stats.iter().for_each(|line| below.append(line));
        let content = column(7);
        content.add_css_class("landing-card-shade");
        content.append(&picture);
        content.append(&lines);
        content.append(&below);
        let glow = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Fill)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        let sleeve = gtk::Overlay::builder().child(&glow).build();
        sleeve.add_overlay(&content);
        sleeve.set_measure_overlay(&content, true);

        let button =
            gtk::Button::builder().child(&sleeve).overflow(gtk::Overflow::Hidden).css_classes(["landing-card"]).build();
        // A click would leave the focus here, and the cards stop for that.
        button.set_focus_on_click(false);
        button.update_property(&[gtk::accessible::Property::KeyShortcuts("Left Right")]);
        let (weak, place) = (self.downgrade(), game.place.to_string());
        button.connect_clicked(move |_| {
            let Some(show) = weak.upgrade() else { return };
            show.imp().moved.set(Some(Instant::now()));
            if i == show.front() {
                // `win.join` reads it like a pasted place ID.
                let _ = show.activate_action("win.join", Some(&place.to_variant()));
            }
        });
        Card { button, art, glow, name, stats, playing, updated, game: game.clone() }
    }

    fn step(&self, by: f64) {
        let imp = self.imp();
        let n = imp.cards.borrow().len();
        if n < 2 {
            return;
        }
        let to = imp.going_to.get() + by;
        imp.going_to.set(if n < 3 { to.rem_euclid(n as f64) } else { to });
        self.face(self.has_focus_inside());
        if let Some(motion) = imp.motion.get() {
            motion.pause();
            motion.set_value_from(imp.at.get());
            motion.set_value_to(imp.going_to.get());
            motion.play();
        }
    }

    /// Only the front card can be focused or read aloud. The arrow keys bring the
    /// others there.
    fn face(&self, focus: bool) {
        let (front, away) = (self.front(), self.imp().away.get());
        let cards = self.imp().cards.borrow();
        let Some(card) = cards.get(front) else { return };
        // Before the old one stops being focusable, or GTK moves the focus on.
        card.button.set_focusable(!away);
        if focus {
            card.button.grab_focus();
        }
        for (i, card) in cards.iter().enumerate() {
            card.button.set_focusable(i == front && !away);
            card.button.update_state(&[gtk::accessible::State::Hidden(i != front || away)]);
        }
        drop(cards);
        self.queue_draw();
    }

    /// Fade the cards by where they are and put the nearest on top, for drawing
    /// and for clicks: both go by the order of the children.
    fn arrange(&self) {
        let imp = self.imp();
        let cards = imp.cards.borrow();
        let mut order: Vec<(f64, &gtk::Button)> = cards
            .iter()
            .enumerate()
            .map(|(i, card)| (offset(i, imp.at.get(), cards.len()).abs(), &card.button))
            .collect();
        for (away, button) in &order {
            let Slot { opacity, content, .. } = slot(*away, 0.0);
            button.set_child_visible(opacity > 0.0);
            button.set_opacity(opacity);
            if let Some(child) = button.child() {
                child.set_opacity(content);
            }
        }
        order.sort_by(|a, b| b.0.total_cmp(&a.0));
        let nearest = order.last().map(|(_, button)| (*button).clone());
        if let Some(nearest) = nearest.filter(|button| self.last_child().as_ref() != Some(button.upcast_ref())) {
            nearest.insert_before(self, gtk::Widget::NONE);
        }
        self.queue_allocate();
    }

    /// The bar is open over it, so it must not be clicked, focused or read.
    pub fn put_away(&self, away: bool) {
        self.imp().away.set(away);
        self.set_can_target(!away);
        self.face(false);
    }
}

pub fn playing(players: u64) -> String {
    format!("{} playing", game_search::grouped(players))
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
    match days {
        ..=0 => "today".into(),
        1 => "yesterday".into(),
        2..=13 => format!("{days} days ago"),
        14..=59 => format!("{} weeks ago", days / 7),
        60..=729 => format!("{} months ago", days / 30),
        _ => format!("{} years ago", days / 365),
    }
}

/// `icon` as a few blocks of its colours. Drawn as big as a card, the scaling
/// blends them into what a wide blur would give, without one in every frame.
fn blurred(icon: &gdk::Texture) -> gdk::Texture {
    const BLOCKS: usize = 5;
    let (w, h) = (icon.width() as usize, icon.height() as usize);
    let mut pixels = vec![0; w * h * 4];
    icon.download(&mut pixels, w * 4);
    let mut sums = [[0u64; 5]; BLOCKS * BLOCKS];
    for (i, pixel) in pixels.chunks_exact(4).enumerate() {
        let sum = &mut sums[i / w * BLOCKS / h * BLOCKS + i % w * BLOCKS / w];
        for (total, channel) in sum.iter_mut().zip(pixel) {
            *total += u64::from(*channel);
        }
        sum[4] += 1;
    }
    let small: Vec<u8> = sums.iter().flat_map(|s| [0, 1, 2, 3].map(|c| (s[c] / s[4].max(1)) as u8)).collect();
    // What `download` writes is Cairo's ARGB32, which is this on x86-64 and ARM64.
    let (side, bytes) = (BLOCKS as i32, glib::Bytes::from_owned(small));
    gdk::MemoryTexture::new(side, side, gdk::MemoryFormat::B8g8r8a8Premultiplied, &bytes, BLOCKS * 4).upcast()
}

/// Two lines for the card. [`known`] is all of it, for the tooltip and a screen
/// reader.
fn in_short(game: &Played, days: Option<i32>) -> [String; 2] {
    let join = |parts: Vec<Option<String>>| parts.into_iter().flatten().collect::<Vec<_>>().join("  ·  ");
    let played = (game.seconds > 0).then(|| play_history::time_played(game.seconds));
    [
        join(vec![played, days.map(ago)]),
        join(vec![game.ping_ms.map(|ms| format!("{ms} ms")), game.fps.map(|fps| format!("{fps} FPS"))]),
    ]
}

/// The time played in every session together, then where the last one was and how
/// it ran. What is not known is left out.
fn known(game: &Played, days: Option<i32>) -> Vec<String> {
    let played = (game.seconds > 0).then(|| format!("Played {}", play_history::time_played(game.seconds)));
    [
        [played, days.map(ago)],
        [game.server.clone(), game.ping_ms.map(|ms| format!("about {ms} ms"))],
        [game.fps.map(|fps| format!("{fps} FPS")), game.low_fps.map(|fps| format!("1% lows {fps}"))],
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
    fn a_card_is_gone_before_it_changes_sides() {
        for n in 1..=MOST {
            for step in 0..n * 100 {
                let at = step as f64 / 100.0;
                for i in 0..n {
                    let (now, next) = (offset(i, at, n), offset(i, at + 0.01, n));
                    if (now - next).abs() > 0.5 {
                        // One step past the middle, so not quite nothing.
                        let seen = slot(now, 9.0).opacity.max(slot(next, 9.0).opacity);
                        assert!(seen < 0.03, "{i} of {n} at {at}: {seen}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_front_card_is_flat_and_its_neighbours_mirror_each_other() {
        assert_eq!(slot(0.0, 150.0), Slot { x: 0.0, depth: 0.0, degrees: 0.0, opacity: 1.0, content: 1.0 });
        let (left, right) = (slot(-1.0, 150.0), slot(1.0, 150.0));
        assert_eq!((left.x, left.degrees), (-right.x, -right.degrees));
        assert_eq!((left.depth, left.opacity), (right.depth, right.opacity));
    }

    #[test]
    fn going_round_takes_the_short_way() {
        assert_eq!(offset(4, 0.0, 5), -1.0);
        assert_eq!(offset(0, 14.0, 5), 1.0);
        assert_eq!([offset(1, 0.0, 2), offset(0, 1.0, 2)], [1.0, -1.0]);
    }

    #[test]
    #[ignore = "requires a GTK display; run alone with isolated XDG directories"]
    fn a_save_changes_the_cards_and_does_not_move_them() {
        use cordial_shell::network::{save, Mode, NetworkConfig};
        adw::init().unwrap();
        // Two profiles whose check fails, so nothing is asked for.
        let dirs = [(); 2].map(|()| tempfile::tempdir().unwrap());
        let refuses = NetworkConfig { mode: Mode::VpnRequired, check: vec!["false".into()] };
        dirs.iter().for_each(|dir| save(dir.path(), &refuses).unwrap());
        let games =
            |seconds| [1, 2, 3].map(|universe| Played { universe, place: universe, seconds, ..Default::default() });
        let show = Slideshow::new();
        show.show(&games(3600), dirs[0].path());
        show.step(1.0);
        show.show(&games(7200), dirs[0].path());
        assert_eq!((show.front(), show.imp().cards.borrow()[1].stats[0].text().as_str()), (1, "2 h"));
        // Another profile starts at its own last game.
        show.show(&games(7200), dirs[1].path());
        assert_eq!(show.front(), 0);
    }

    #[test]
    fn a_card_leaves_out_what_is_not_known() {
        let game = Played { seconds: 9000, ping_ms: Some(16), fps: Some(60), low_fps: Some(55), ..Default::default() };
        assert_eq!(known(&game, Some(1)), ["Played 2 h 30 min  ·  yesterday", "about 16 ms", "60 FPS  ·  1% lows 55"]);
        assert!(known(&Played::default(), None).is_empty());
        assert_eq!(in_short(&game, Some(1)), ["2 h 30 min  ·  yesterday", "16 ms  ·  60 FPS"]);
        assert_eq!(in_short(&Played::default(), None), ["", ""]);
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

    #[test]
    fn a_picture_is_blurred_into_its_own_colours() {
        // The left half red and the right half blue, both opaque.
        let row: Vec<u8> = (0..20).flat_map(|x| if x < 10 { [0, 0, 255, 255] } else { [255, 0, 0, 255] }).collect();
        let bytes = glib::Bytes::from_owned(row.repeat(20));
        let icon = gdk::MemoryTexture::new(20, 20, gdk::MemoryFormat::B8g8r8a8Premultiplied, &bytes, 80);
        let small = blurred(icon.upcast_ref());
        let mut pixels = vec![0; 100];
        small.download(&mut pixels, 20);
        assert_eq!((&pixels[..4], &pixels[16..20]), (&[0, 0, 255, 255][..], &[255, 0, 0, 255][..]));
    }
}
