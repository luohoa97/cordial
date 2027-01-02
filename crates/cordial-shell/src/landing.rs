//! The launcher's page: the logo, what is installed, Play and Join, and the
//! games played before.
//!
//! Join is one widget that grows from a pill into the text field while Play
//! slides to its right end, so every child is placed from one number. That is
//! [`Page`]; [`Layout::at`] is all of the geometry and has no GTK. All layouts
//! are the same widgets in other places, so a window made smaller keeps its
//! focus and what was typed.
//!
//! Both buttons only activate `win.launch` and `win.join`; what those mean, and
//! refusing them, stays in `window/`.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use cordial_shell::branding;
use cordial_shell::character;
use cordial_shell::i18n::{fill, tr};
use cordial_shell::play_history::{self, Played};
use cordial_shell::profile;
use cordial_update::store;
use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::gtk::{gdk, gio, glib, graphene, gsk};
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use crate::deep_link;
use crate::game_search::{Asker, Game};
use crate::played::{self, Shelf};
use crate::shell_config::{LauncherLayout, ShellConfig};
use crate::sleigh::{self, Sleigh};
use crate::snow::Snow;

mod layout;
mod others;
mod parts;
mod player;
mod search;
mod style;

use layout::{Layout, Rect, Wants, OPEN_GO};
use parts::{join_and_play, name_lines, player_panel, search_field, search_results, Parts};
use player::all_played;
use search::is_link;
use style::{blurred, is_near, BLURRED, CLASSES, CSS, REDRAW};
pub use style::{glyph, logo_texture, set_class, Glyph};

/// How long the bar takes to open. The CSS in `style` repeats it for the corners.
const MOTION_MS: u32 = 300;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Page {
        pub(super) parts: std::cell::OnceCell<Parts>,
        pub(super) motion: std::cell::OnceCell<adw::TimedAnimation>,
        pub(super) t: Cell<f64>,
        pub(super) open: Cell<bool>,
        /// Kept only because a dropped monitor stops watching.
        pub(super) builds: RefCell<Option<gio::FileMonitor>>,
        /// The profile's play history, its file being watched, and which file.
        pub(super) history: RefCell<Vec<Played>>,
        pub(super) watched: RefCell<Option<(PathBuf, gio::FileMonitor)>>,
        /// Which layout the text was last lined up for.
        pub(super) pocket: Cell<bool>,
        /// Which of the other layouts the page has now, if any. A small window has
        /// none of them.
        pub(super) other: Cell<Option<LauncherLayout>>,
        /// Whether a link waits for Play, which then opens it and joins nothing on
        /// the page.
        pub(super) waiting: Cell<bool>,
        /// How far the page goes up under the header bar.
        pub(super) top: Cell<f64>,
        /// The picture behind everything, and the one it was made from.
        pub(super) behind: RefCell<Option<(gdk::Texture, gdk::Texture)>>,
        /// The logo, and how many pixels across it was drawn, and where it goes.
        pub(super) logo: RefCell<Option<(i32, gdk::Texture)>>,
        pub(super) logo_at: Cell<Option<graphene::Rect>>,
        /// It was drawn less than [`REDRAW`] ago.
        pub(super) logo_waits: Cell<bool>,
        /// Only with Frostbite.
        pub(super) sleigh: RefCell<Option<Sleigh>>,
        /// The row of each of `games`, in the same order.
        pub(super) shown: RefCell<Vec<gtk::Button>>,
        pub(super) power: std::cell::OnceCell<gio::PowerProfileMonitor>,
        /// The profile whose player was asked for, whether for one in 3D, and for which
        /// layout.
        pub(super) player_of: RefCell<Option<(PathBuf, bool, LauncherLayout)>>,
        /// Who that turned out to be.
        pub(super) user: Cell<Option<u64>>,
        pub(super) config: std::cell::OnceCell<Rc<RefCell<ShellConfig>>>,
        /// The rows under the bar, each with what joining it gives `win.join` and
        /// its name.
        pub(super) found: RefCell<Vec<(gtk::Button, String, String)>>,
        pub(super) selected: Cell<Option<usize>>,
        /// The games in the rows, kept while the next answer is on its way.
        pub(super) games: RefCell<Vec<Game>>,
        /// Counts edits, so an answer to an older one is dropped.
        pub(super) edit: Cell<u64>,
        /// The profile the last search was made for.
        pub(super) asker: RefCell<Option<Arc<Asker>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Page {
        const NAME: &'static str = "CordialLandingPage";
        type Type = super::Page;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Page {
        fn dispose(&self) {
            while let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl Page {
        /// The logo at `size`, redrawn only when that or the scale changes. A
        /// texture, because GSK repeats a `GtkDrawingArea`'s cairo drawing on
        /// the CPU for every frame of the bar sliding. Drawing takes 9 ms at
        /// 1080 px and 30 ms at twice that, so a resize shows the last one
        /// stretched by up to 5% until [`REDRAW`] is over.
        pub(super) fn logo(&self, size: f64) -> Option<gdk::Texture> {
            let scale = self.obj().native().and_then(|n| n.surface()).map_or(1.0, |s| s.scale());
            let pixels = (size * scale).ceil() as i32;
            if let Some((drawn, texture)) = self.logo.borrow().as_ref()
                && (*drawn == pixels || self.logo_waits.get() && is_near(*drawn, pixels))
            {
                return Some(texture.clone());
            }
            let texture = match super::logo_texture(pixels) {
                Ok(texture) => texture,
                Err(e) => {
                    tracing::debug!(target: "window", "could not draw the logo: {e}");
                    return None;
                }
            };
            *self.logo.borrow_mut() = Some((pixels, texture.clone()));
            if !self.logo_waits.replace(true) {
                let weak = self.obj().downgrade();
                glib::timeout_add_local_once(REDRAW, move || {
                    if let Some(page) = weak.upgrade() {
                        page.imp().logo_waits.set(false);
                        page.queue_draw();
                    }
                });
            }
            Some(texture)
        }

        /// The chosen game's picture over the whole window, darker where the words are.
        fn draw_behind(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            let whole = graphene::Rect::new(0.0, 0.0, w, h);
            snapshot.append_color(&gdk::RGBA::new(0.09, 0.09, 0.105, 1.0), &whole);
            let picture = self.parts.get().and_then(|p| p.played.chosen_picture());
            let mut behind = self.behind.borrow_mut();
            if behind.as_ref().map(|(of, _)| of) != picture.as_ref() {
                let renderer = obj.native().and_then(|native| native.renderer());
                *behind = picture.zip(renderer).and_then(|(of, by)| Some((of.clone(), super::blurred(&of, &by)?)));
            }
            if let Some((_, blurred)) = &*behind {
                let size = (w / super::BLURRED.0).max(h / super::BLURRED.1);
                let (across, down) = (super::BLURRED.0 * size, super::BLURRED.1 * size);
                let at = graphene::Rect::new((w - across) / 2.0, (h - down) / 2.0, across, down);
                snapshot.push_clip(&whole);
                snapshot.append_scaled_texture(blurred, gsk::ScalingFilter::Linear, &at);
                snapshot.pop();
            }
            let shade = |alpha| gdk::RGBA::new(0.08, 0.08, 0.09, alpha);
            let stops = [(0.12, 0.91), (0.52, 0.6), (1.0, 0.13)].map(|(at, a)| gsk::ColorStop::new(at, shade(a)));
            let (mut from, mut to) = (graphene::Point::new(0.0, 0.0), graphene::Point::new(w, 0.0));
            if obj.direction() == gtk::TextDirection::Rtl {
                std::mem::swap(&mut from, &mut to);
            }
            snapshot.append_linear_gradient(&whole, &from, &to, &stops);
        }

        /// The character's shadow on the ground it stands on.
        fn draw_ground(&self, snapshot: &gtk::Snapshot, p: &Parts) {
            // It stays on the card beside the open bar, and is gone with the character
            // elsewhere.
            let on_card = self.other.get() == Some(LauncherLayout::PlayerCard);
            // Roblox's flat picture is taken from higher up, and has its feet anywhere.
            let there = p.figure.is_solid();
            let Some(at) = p.figure.compute_bounds(&*self.obj()).filter(|_| there) else { return };
            let strength = if on_card { 0.42 } else { 0.42 * (1.0 - self.t.get() as f32) };
            let middle =
                graphene::Point::new(at.x() + at.width() / 2.0, at.y() + at.height() * character::GROUND as f32);
            let (across, down) = (at.width() * 0.34, at.height() * 0.035);
            let whole = graphene::Rect::new(middle.x() - across, middle.y() - down, 2.0 * across, 2.0 * down);
            let stops = [(0.0, strength), (0.55, strength * 0.55), (1.0, 0.0)]
                .map(|(at, a)| gsk::ColorStop::new(at, gdk::RGBA::new(0.0, 0.0, 0.0, a)));
            snapshot.append_radial_gradient(&whole, &middle, across, down, 0.0, 1.0, &stops);
        }

        fn draw_logo(&self, snapshot: &gtk::Snapshot) {
            if let Some(at) = self.logo_at.get() {
                let solid = self.parts.get().is_some_and(|p| p.character.is_solid());
                if let Some(logo) = (!solid).then(|| self.logo(f64::from(at.width()))).flatten() {
                    snapshot.append_texture(&logo, &at);
                }
            }
        }
    }

    impl WidgetImpl for Page {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let other = self.other.get();
            match other {
                Some(LauncherLayout::Backdrop) => self.draw_behind(snapshot),
                Some(_) => {}
                None => self.draw_logo(snapshot),
            }
            let sleigh = self.sleigh.borrow();
            // Not on the small icon of the other layouts.
            let logo_at = self.logo_at.get().filter(|_| other.is_none());
            let mut next = self.obj().first_child();
            while let Some(child) = next {
                self.obj().snapshot_child(&child, snapshot);
                // On the solid logo and around its rider, but under the text.
                if let (Some(p), Some(sleigh), Some(logo)) = (self.parts.get(), &*sleigh, logo_at) {
                    let at = sleigh::on_logo(&logo);
                    if child == p.character {
                        sleigh.draw_snow(snapshot, &logo);
                        sleigh.draw_back(snapshot, &at, p.rider.is_solid());
                    } else if child == p.rider {
                        sleigh.draw_front(snapshot, &at);
                    }
                }
                if let Some(p) = self.parts.get().filter(|_| other.is_some()) {
                    if child == p.panel {
                        // It fades with the name beside it, and on the sidebar both stay.
                        let stays = other == Some(LauncherLayout::Sidebar);
                        snapshot.push_opacity(if stays { 1.0 } else { 1.0 - self.t.get() });
                        self.draw_logo(snapshot);
                        snapshot.pop();
                    } else if child == p.played.others().cover {
                        self.draw_ground(snapshot, p);
                    }
                }
                next = child.next_sibling();
            }
        }

        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let least = self.parts.get().map_or((0.0, 0.0), |p| {
                let text = p.text.measure(gtk::Orientation::Horizontal, -1).0;
                self.wants(p, LauncherLayout::Shelf, (f64::MAX, f64::MAX)).least(text.into())
            });
            let (least, wanted) = match orientation {
                gtk::Orientation::Horizontal => (least.0.ceil() as i32, 1024),
                _ => ((least.1 + self.top.get()).ceil() as i32, 754 + self.top.get() as i32),
            };
            (least, wanted.max(least), -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let Some(p) = self.parts.get() else { return };
            let (w, h) = (f64::from(width), f64::from(height));
            let (wants, at) = self.placed(p, w, h, self.t.get());
            // Placed as if the bar were closed: they fade and do not move.
            let (_, shut) = self.placed(p, w, h, 0.0);
            if self.pocket.replace(at.pocket) != at.pocket {
                self.obj().line_up(at.pocket);
            }
            if self.other.replace(at.other) != at.other {
                self.obj().wear(at.other);
            }
            // At its large size a name was cut off in its second word in the smallest
            // backdrop. From the width only, so it cannot go back and forth.
            super::set_class(&p.played.others().about, "narrow", w < 880.0);
            // Mirrored here for right to left. GTK mirrors margins and labels
            // but not an allocation of one's own, so Play covered the text.
            let rtl = self.obj().direction() == gtk::TextDirection::Rtl;
            let mirrored = |x: f64, across: f64| if rtl { w - across - x } else { x };
            let place = |child: &gtk::Widget, (x, y, w, h): Rect| {
                // GTK warns about a widget that was not asked before.
                let (least_w, ..) = child.measure(gtk::Orientation::Horizontal, -1);
                let w = (w as i32).max(least_w);
                let (least_h, ..) = child.measure(gtk::Orientation::Vertical, w);
                let to = gsk::Transform::new().translate(&graphene::Point::new(x as f32, y as f32));
                child.allocate(w, (h as i32).max(least_h), -1, Some(to));
            };
            let put = |child: &gtk::Widget, (x, y, w, h): Rect| {
                let w = w.max(child.measure(gtk::Orientation::Horizontal, -1).0.into());
                place(child, (mirrored(x, w), y, w, h));
            };

            place(p.snow.upcast_ref(), (0.0, 0.0, w, h));
            p.snow.set_shelf(at.shelf.map(|(_, y, ..)| y as f32));
            // Neither the logo nor the sleigh is turned round right to left.
            let logo = at.art.map(|(x, y, side, _)| [mirrored(x, side), y, side]);
            let rect = |[x, y, side]: [f64; 3]| graphene::Rect::new(x as f32, y as f32, side as f32, side as f32);
            self.logo_at.set(logo.map(rect));
            self.obj().queue_draw();
            // The other layouts have it as a small flat icon.
            let large = logo.filter(|_| at.other.is_none());
            p.rider.set_child_visible(large.is_some());
            p.character.set_child_visible(large.is_some());
            if let (Some(logo), Some((x, y, side, _))) = (large, shut.art) {
                let sleigh = sleigh::on_logo(&rect(logo));
                let (at, page) = character::place_rider(sleigh.x().into(), sleigh.y().into(), sleigh.width().into());
                p.rider.set_region(page);
                place(p.rider.upcast_ref(), at.into());
                // One size whatever the bar does, so that opening it only moves it.
                let closed = mirrored(x, side);
                let ((x, y, across, down), region) = character::place([closed, y, side], w, h);
                p.character.set_region(region);
                place(p.character.upcast_ref(), (x + logo[0] - closed, y, across, down));
            }

            let (x, y, across, _) = at.title;
            let scale = (across / wants.title.0) as f32;
            let to = graphene::Point::new(mirrored(x, across) as f32, y as f32);
            let to = gsk::Transform::new().translate(&to).scale(scale, scale);
            p.title.allocate(wants.title.0 as i32, wants.title.1 as i32, -1, Some(to));
            // The backdrop has no room for them beside its small name.
            p.text.set_child_visible(at.text.3 > 0.0);
            if at.text.3 > 0.0 {
                put(p.text.upcast_ref(), at.text);
            }
            for (child, at) in [
                (p.panel.upcast_ref::<gtk::Widget>(), at.panel),
                (p.played.others().cover.upcast_ref(), at.cover),
                (p.played.others().about.upcast_ref(), at.about),
                (p.figure.upcast_ref(), at.figure),
                // Roblox's picture is a square with the feet a little higher up.
                (p.stand_in.upcast_ref(), at.figure.map(|(x, y, w, h)| (x - (h - w) / 2.0, y, h, h))),
            ] {
                child.set_child_visible(at.is_some());
                if let Some(at) = at {
                    put(child, at);
                }
            }
            if let Some((_, _, across, down)) = at.figure {
                p.figure.set_region([0.0, 0.0, across, down]);
            }

            let (shelf, row) = (p.played.upcast_ref::<gtk::Widget>(), p.played.row().upcast_ref::<gtk::Widget>());
            // Asked before they are hidden: GTK only takes the focus away in the next
            // frame, and then gives it to the first button of the window.
            let list = p.played.others().view.upcast_ref::<gtk::Widget>();
            let home = p.home.upcast_ref::<gtk::Widget>();
            let come_and_go = [(shelf, at.shelf), (row, at.row), (list, at.games), (home, at.home)];
            let lost = come_and_go
                .into_iter()
                .any(|(games, at)| at.is_none() && (games.is_focus() || played::has_focus_inside(games)));
            for (games, at) in come_and_go {
                games.set_child_visible(at.is_some());
                if let Some(at) = at {
                    put(games, at);
                }
            }
            put(p.field.upcast_ref(), at.field);
            put(p.go.upcast_ref(), at.go);
            put(p.result.upcast_ref(), at.result);
            // The other one stands for the same games.
            if lost {
                let taken = at.shelf.is_some() && p.played.focus_first();
                let into = |games: &gtk::Widget, at: Option<Rect>| {
                    at.is_some() && games.child_focus(gtk::DirectionType::TabForward)
                };
                if !taken && !into(row, at.row) && !into(list, at.games) {
                    p.go.grab_focus();
                }
            }
        }
    }

    impl Page {
        /// Where everything is on a page of this size, in the layout from Settings or,
        /// where that does not fit, the one for the size.
        fn placed(&self, p: &Parts, w: f64, h: f64, t: f64) -> (Wants, Layout) {
            let (top, which) = (self.top.get(), self.obj().chosen_layout());
            let h = h - top;
            if which != LauncherLayout::Shelf && others::has_room(w, h) {
                let wants = self.wants(p, which, (w, h));
                if let Some(at) = Layout::chosen(which, w, h, top, t, &wants) {
                    return (wants, at);
                }
            }
            let wants = self.wants(p, LauncherLayout::Shelf, (w, h));
            (wants, Layout::at(w, h, t, &wants).lowered(top))
        }

        fn wants(&self, p: &Parts, which: LauncherLayout, (width, height): (f64, f64)) -> Wants {
            let across = |child: &gtk::Widget| f64::from(child.measure(gtk::Orientation::Horizontal, -1).1);
            let down = |child: &gtk::Widget, width: f64| {
                f64::from(child.measure(gtk::Orientation::Vertical, width.floor() as i32).1)
            };
            let title = across(p.title.upcast_ref());
            let text = across(p.text.upcast_ref());
            let games = |child: &gtk::Widget| if p.played.is_empty() { 0.0 } else { down(child, -1.0) };
            let wants = Wants {
                go: across(p.go.upcast_ref()),
                join: across(p.join.upcast_ref()),
                title: (title, down(p.title.upcast_ref(), title)),
                text: (text, down(p.text.upcast_ref(), others::text_room(which, width).min(text))),
                shelf: games(p.played.upcast_ref()),
                row: games(p.played.row().upcast_ref()),
                home: 0.0,
                about: 0.0,
                tiles: 0.0,
                games: 0.0,
                who: 0.0,
            };
            if which == LauncherLayout::Shelf {
                return wants;
            }
            let list = games(p.played.others().view.upcast_ref());
            Wants {
                home: across(p.home.upcast_ref()),
                about: match others::about_room(which, width, height) {
                    0.0 => 0.0,
                    room => {
                        let lacks = match which {
                            LauncherLayout::Sidebar => p.played.others().about_lacks(room.floor() as i32),
                            _ => 0,
                        };
                        down(p.played.others().about.upcast_ref(), room) + f64::from(lacks)
                    }
                },
                tiles: list,
                games: list,
                who: down(p.who.upcast_ref(), -1.0),
                ..wants
            }
        }
    }
}

glib::wrapper! {
    pub struct Page(ObjectSubclass<imp::Page>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Page {
    /// `note` is the profile's caption, hidden unless it has something to say
    /// that changes what Play does. See `profile_switcher`.
    pub fn new(note: &gtk::Label, config: Rc<RefCell<ShellConfig>>) -> Page {
        let page: Page = glib::Object::new();
        let _ = page.imp().config.set(config);
        page.add_css_class("landing");
        page.set_overflow(gtk::Overflow::Hidden);

        let css = gtk::CssProvider::new();
        css.load_from_string(&[CSS, played::CSS, played::OTHERS_CSS, crate::settings::CARD_CSS].concat());
        gtk::style_context_add_provider_for_display(
            &WidgetExt::display(&page),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );

        let (title, text, roblox) = name_lines(note);
        let (join, go, go_label) = join_and_play();
        let (field, entry) = search_field(&join);
        let (result, rows) = search_results();

        let played = Shelf::new();
        let character =
            character::View::new(character::Scene::Logo(branding::current()), crate::live_settings::any_running);
        let rider = character::View::new(character::Scene::Sleigh, crate::live_settings::any_running);
        let figure = character::View::new(character::Scene::Standing, crate::live_settings::any_running);
        figure.add_css_class("landing-figure");
        let stand_in = gtk::Picture::builder()
            .can_target(false)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .css_classes(["landing-figure"])
            .build();

        let (panel, scene, who, who_name, who_played) = player_panel();
        let home = gtk::Button::builder()
            .label(tr("Home"))
            .tooltip_text(tr("Open Roblox without joining a game"))
            .css_classes(["landing-home"])
            .build();
        // What the profile has to say changes what Play does, so it is there too.
        let note_again = gtk::Label::builder().xalign(0.0).wrap(true).css_classes(["caption"]).build();
        for property in ["label", "visible"] {
            note.bind_property(property, &note_again, property).sync_create().build();
        }
        played.others().note.append(&note_again);
        // In this order, so Play is drawn over the field it slides into.
        character.set_parent(&page);
        rider.set_parent(&page);
        let snow = Snow::new();
        snow.set_parent(&page);
        for view in [&rider, &figure] {
            let weak = page.downgrade();
            view.connect_visible_notify(move |view| {
                if let Some(page) = weak.upgrade().filter(|_| view.has_failed()) {
                    page.show_picture();
                }
            });
        }
        panel.set_parent(&page);
        played.others().cover.set_parent(&page);
        stand_in.set_parent(&page);
        figure.set_parent(&page);
        title.set_parent(&page);
        text.set_parent(&page);
        played.others().about.set_parent(&page);
        played.others().view.set_parent(&page);
        home.set_parent(&page);
        played.set_parent(&page);
        played.row().set_parent(&page);
        result.set_parent(&page);
        field.set_parent(&page);
        go.set_parent(&page);

        page.connect_controls(&join, &home, &played, &go, &entry);
        page.make_motion();
        let parts = Parts {
            figure,
            stand_in,
            panel,
            scene,
            who,
            who_name,
            who_played,
            home,
            character,
            rider,
            snow,
            title,
            text,
            played,
            roblox,
            field,
            join,
            entry,
            go,
            go_label,
            result,
            rows,
        };
        let _ = page.imp().parts.set(parts);
        page.line_up(false);

        let click = gtk::GestureClick::new();
        let weak = page.downgrade();
        click.connect_released(move |_, _, x, y| {
            if let Some(page) = weak.upgrade().filter(|page| page.imp().open.get() && !page.is_on_bar(x, y)) {
                page.collapse();
            }
        });
        page.add_controller(click);

        page.follow_animation_settings();

        page
    }

    fn connect_controls(
        &self,
        join: &gtk::Button,
        home: &gtk::Button,
        played: &Shelf,
        go: &gtk::Button,
        entry: &gtk::Text,
    ) {
        let weak = self.downgrade();
        join.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.expand("");
            }
        });
        let weak = self.downgrade();
        home.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                let _ = page.activate_action("win.home", None);
            }
        });
        let weak = self.downgrade();
        played.connect_choice(move || {
            if let Some(page) = weak.upgrade().filter(|page| page.imp().open.get()) {
                page.collapse();
            }
        });
        let weak = self.downgrade();
        go.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.go();
            }
        });
        // Backdrop shows the last game only behind the page, so Play has its menu.
        let weak = self.downgrade();
        played.offer_menu(go, move |shelf| {
            let page = weak.upgrade().filter(|page| page.plays_a_game() && !page.imp().open.get());
            page.map(|_| shelf.chosen())
        });
        let weak = self.downgrade();
        entry.connect_changed(move |_| {
            if let Some(page) = weak.upgrade() {
                page.typed();
            }
        });
        // Not the window's default widget: Settings is a dialog inside the same
        // window, and Return on a row there started Roblox behind it.
        let weak = self.downgrade();
        entry.connect_activate(move |_| {
            if let Some(page) = weak.upgrade() {
                page.go();
            }
        });
    }

    /// What slides the bar open and shut.
    fn make_motion(&self) {
        let weak = self.downgrade();
        let target = adw::CallbackAnimationTarget::new(move |t| {
            if let Some(page) = weak.upgrade() {
                page.imp().t.set(t);
                page.queue_allocate();
            }
        });
        let motion = adw::TimedAnimation::new(self, 0.0, 1.0, MOTION_MS, target);
        motion.set_easing(adw::Easing::EaseOutQuart);
        let _ = self.imp().motion.set(motion);
    }

    /// Nothing moves with animations off or on battery saver.
    fn follow_animation_settings(&self) {
        // Both can change while this is open, and the monitor only learns what
        // the desktop is set to a moment after it is made.
        let power = gio::PowerProfileMonitor::get_default();
        let weak = self.downgrade();
        power.connect_power_saver_enabled_notify(move |_| {
            if let Some(page) = weak.upgrade() {
                page.show_player();
            }
        });
        let _ = self.imp().power.set(power);
        let weak = self.downgrade();
        self.settings().connect_gtk_enable_animations_notify(move |_| {
            if let Some(page) = weak.upgrade() {
                page.show_player();
            }
        });
    }

    fn parts(&self) -> &Parts {
        self.imp().parts.get().expect("set before new() returns")
    }

    /// The lines under the name begin with it, or are in the middle under it.
    fn line_up(&self, middle: bool) {
        let (at, justify) = if middle { (0.5, gtk::Justification::Center) } else { (0.0, gtk::Justification::Left) };
        let mut next = self.parts().text.first_child();
        while let Some(line) = next {
            next = line.next_sibling();
            if let Ok(line) = line.downcast::<gtk::Label>() {
                line.set_xalign(at);
                line.set_justify(justify);
            }
        }
    }

    /// The layout from Settings as [`Page::describe`] last took it up, which a small
    /// window does not have. Not the config's own: Settings writes that first, and a
    /// resize in between had the new places with the old lists.
    fn chosen_layout(&self) -> LauncherLayout {
        self.parts().played.layout()
    }

    /// Whether the page wants to go up under the header bar. By what Settings says and
    /// not by what fits: the page's height would depend on that, and it on the height.
    pub fn goes_under_the_bar(&self) -> bool {
        self.chosen_layout() != LauncherLayout::Shelf
    }

    /// How much of the page the header bar is over.
    pub fn set_top(&self, top: i32) {
        if self.imp().top.replace(top.into()) != f64::from(top) {
            self.colour_the_bar();
            self.queue_resize();
        }
    }

    /// The header bar's words are white only while the picture is under them. A
    /// banner leaves the backdrop below the bar, where white could not be read in
    /// light colours.
    fn colour_the_bar(&self) {
        if let Some(root) = self.root() {
            let imp = self.imp();
            let behind = imp.top.get() > 0.0 && imp.other.get() == Some(LauncherLayout::Backdrop);
            set_class(&root, "over-picture", behind);
        }
    }

    /// The colours for one of the other layouts. No sizes, which choose the layout.
    fn wear(&self, other: Option<LauncherLayout>) {
        let p = self.parts();
        for (layout, class) in CLASSES {
            set_class(self, class, other == Some(layout));
            set_class(&p.panel, class, other == Some(layout));
        }
        self.colour_the_bar();
        let on_card = other == Some(LauncherLayout::PlayerCard);
        p.scene.set_visible(on_card);
        p.who.set_visible(on_card);
        self.describe_play();
    }

    /// Which game Play is for is only written beside it.
    fn describe_play(&self) {
        let p = self.parts();
        // Not while the bar is open, where it says Join for what was found.
        if self.plays_a_game() && !self.imp().open.get() {
            let name = p.played.others().name.upcast_ref::<gtk::Accessible>();
            p.go.update_relation(&[gtk::accessible::Relation::DescribedBy(&[name])]);
        } else {
            p.go.reset_relation(gtk::AccessibleRelation::DescribedBy);
        }
    }

    /// Whether a link from outside waits for Play.
    pub fn set_link_waiting(&self, waiting: bool) {
        if self.imp().waiting.replace(waiting) != waiting {
            self.describe_play();
        }
    }

    /// Whether Play joins the game on the page, and does not only open Roblox.
    fn plays_a_game(&self) -> bool {
        let on_a_game = matches!(self.imp().other.get(), Some(LauncherLayout::Sidebar | LauncherLayout::Backdrop));
        // Joining that would take the waiting link's place.
        on_a_game && !self.imp().waiting.get()
    }

    /// What the focus starts on.
    pub fn first_focus(&self) -> &gtk::Button {
        &self.parts().go
    }

    /// Say which Roblox Play starts, now and whenever the store or the profile
    /// changes, and show what the profile has played.
    pub fn describe(&self) {
        self.parts().roblox.set_text(&roblox_line(&self.config().borrow()));
        self.parts().played.set_layout(self.config().borrow().launcher_layout);
        self.show_history();
        self.show_player();
        // What was asked for one profile is not for the next, which may require a
        // VPN that the other did not.
        let before = self.imp().asker.borrow().clone();
        if before.is_some_and(|before| self.asker().is_none_or(|now| !Arc::ptr_eq(&before, &now))) {
            self.clear_rows();
            self.typed();
        }
    }

    fn show_history(&self) {
        let Ok(dir) = profile::dir(&self.config().borrow().profile) else { return };
        let games = play_history::load(&dir).unwrap_or_else(|e| {
            tracing::warn!(target: "window", "could not read the play history: {e}");
            Vec::new()
        });
        self.parts().played.show(&games, &dir);
        self.parts().who_played.set_text(&all_played(&games));
        self.imp().history.replace(games);
        self.queue_allocate();

        // A client writes it while the launcher is open, and Settings clears it.
        let path = play_history::path_in(&dir);
        if self.imp().watched.borrow().as_ref().is_some_and(|(watched, _)| *watched == path) {
            return;
        }
        let file = gio::File::for_path(&path);
        let monitor = match file.monitor_file(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) {
            Ok(monitor) => monitor,
            Err(e) => return tracing::debug!(target: "window", "not watching the play history: {e}"),
        };
        let weak = self.downgrade();
        monitor.connect_changed(move |_, _, _, _| {
            if let Some(page) = weak.upgrade() {
                page.show_history();
            }
        });
        self.imp().watched.replace(Some((path, monitor)));
    }

    fn config(&self) -> &Rc<RefCell<ShellConfig>> {
        self.imp().config.get().expect("set before new() returns")
    }

    /// Re-describe when a build is installed or removed, whichever of the
    /// updater, Settings or another Cordial did it.
    pub fn watch_builds(&self) {
        let root = gio::File::for_path(store::root());
        let monitor = match root.monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) {
            Ok(monitor) => monitor,
            Err(e) => return tracing::debug!(target: "window", "not watching the Roblox builds: {e}"),
        };
        let weak = self.downgrade();
        monitor.connect_changed(move |_, _, _, _| {
            if let Some(page) = weak.upgrade() {
                page.describe();
            }
        });
        *self.imp().builds.borrow_mut() = Some(monitor);
    }

    /// Open the bar with `text` in it and the caret after that.
    pub fn expand(&self, text: &str) {
        let p = self.parts();
        self.set_open(true);
        p.entry.set_text(text);
        p.entry.grab_focus_without_selecting();
        p.entry.set_position(-1);
    }

    pub fn collapse(&self) {
        self.set_open(false);
        let p = self.parts();
        p.entry.set_text("");
        p.go.grab_focus();
    }

    /// Whether a point is on the bar or in what was found, also between two
    /// rows. Below the last row it is not, though the list reaches further.
    fn is_on_bar(&self, x: f64, y: f64) -> bool {
        let p = self.parts();
        let (x, y) = (x as f32, y as f32);
        let on = |bounds: &graphene::Rect| bounds.contains_point(&graphene::Point::new(x, y));
        let rows_end =
            p.rows.last_child().and_then(|row| row.compute_bounds(self)).map_or(0.0, |row| row.y() + row.height());
        p.field.compute_bounds(self).is_some_and(|field| on(&field))
            || p.result.compute_bounds(self).is_some_and(|list| on(&list) && y <= rows_end)
    }

    fn set_open(&self, open: bool) {
        let imp = self.imp();
        if imp.open.replace(open) == open {
            return;
        }
        let p = self.parts();
        // What is faded out must not be clicked, focused or read aloud either.
        p.join.set_can_target(!open);
        p.join.set_can_focus(!open);
        p.join.update_state(&[gtk::accessible::State::Hidden(open)]);
        p.entry.set_can_target(open);
        p.entry.set_can_focus(open);
        p.entry.update_state(&[gtk::accessible::State::Hidden(!open)]);
        p.result.set_can_target(open);
        p.result.set_can_focus(open);
        p.played.put_away(open);
        p.character.hold(open);
        p.rider.hold(open);
        p.figure.hold(open);
        p.home.set_can_target(!open);
        p.home.set_can_focus(!open);
        p.home.update_state(&[gtk::accessible::State::Hidden(open)]);
        self.describe_play();
        self.end_text_before_button();
        if open {
            self.add_css_class("open");
        } else {
            self.remove_css_class("open");
        }
        if let Some(motion) = imp.motion.get() {
            motion.pause();
            motion.set_value_from(imp.t.get());
            motion.set_value_to(if open { 1.0 } else { 0.0 });
            motion.play();
        }
    }

    /// The button lies over the end of the bar, and its word can be a long one.
    fn end_text_before_button(&self) {
        let p = self.parts();
        let button = p.go.measure(gtk::Orientation::Horizontal, -1).1.max(OPEN_GO as i32);
        p.entry.set_margin_end(button + 22);
    }

    /// Play, or join the selected row. An empty bar is not a refusal: Return
    /// there means the same as Return with the bar closed.
    fn go(&self) {
        let typed = self.parts().entry.text().to_string();
        if typed.trim().is_empty() {
            if self.plays_a_game() {
                self.parts().played.join_chosen();
            } else {
                let _ = self.activate_action("win.launch", None);
            }
            return;
        }
        let text = match self.selected() {
            Some(join) => join,
            // `win.join` says what is wrong with it.
            None if is_link(&typed) => typed,
            // Still searching, or nothing was found.
            None => return,
        };
        // Closed only when the join was accepted, so a refused paste can be
        // corrected. Closed first, because a dialog the join raises gives focus
        // back to whatever had it, and a closed bar cannot take it.
        if deep_link::from_pasted(&text).is_ok() {
            self.collapse();
        }
        let _ = self.activate_action("win.join", Some(&text.to_variant()));
    }
}

/// The third line: which Roblox Play starts, and when Cordial got it.
fn roblox_line(config: &ShellConfig) -> String {
    // Decided in the order `window/start_game.rs` decides what to launch.
    let vr = config.game_runtime.as_deref() == Some(crate::runtime_versions::ANDROID_VR_ID);
    if !vr {
        if crate::launch::effective_runtime(config.game_runtime.as_deref()) == Some("rosemary") {
            return match cordial_update::rosemary::current_version(&cordial_update::rosemary::root()) {
                Some(v) => format!("Rosemary {v}"),
                None => "Rosemary".into(),
            };
        }
        if crate::install::override_apk().is_some() {
            return tr("Roblox from CORDIAL_APK");
        }
    }
    let dir: Option<PathBuf> = profile::dir(&config.profile).ok();
    let entry = if vr { cordial_update::quest::current() } else { crate::install::selected(dir.as_deref()) };
    let Some(entry) = entry else {
        // A pin to a build that is gone is not an empty store.
        return match dir.as_deref().and_then(profile::pinned_version) {
            _ if vr => tr("No Quest build imported yet"),
            Some(pin) => fill(&tr("Roblox {version} is not downloaded"), &[("version", &pin)]),
            None => tr("Roblox is not downloaded yet"),
        };
    };
    // A pinned build is the user's own choice, and not held back.
    if !vr
        && dir.as_deref().and_then(profile::pinned_version).is_none()
        && crate::install::held_back_version().is_some()
    {
        let roblox = with_date(&entry.version, None);
        return fill(&tr("{roblox}  ·  newest build held back"), &[("roblox", &roblox)]);
    }
    // When Cordial filed it, not when Roblox built it: every entry in the
    // archive is dated 1981.
    let filed = entry
        .provenance
        .and_then(|p| p.at)
        .and_then(|at| glib::DateTime::from_unix_local(i64::try_from(at).ok()?).ok())
        .and_then(|d| d.format("%-d %b %Y").ok());
    with_date(&entry.version, filed.as_deref())
}

/// `2.749.0.1427` as `2.749`, which is what people call it.
fn with_date(version: &str, date: Option<&str>) -> String {
    let short = version.split('.').take(2).collect::<Vec<_>>().join(".");
    match date {
        Some(date) => fill(&tr("Roblox {version}  ·  updated {date}"), &[("version", &short), ("date", &date)]),
        None => format!("Roblox {short}"),
    }
}

#[cfg(test)]
mod tests;
