//! The games played in the layouts that can be chosen instead of the shelf: in a list
//! at the side or on the right, or as tiles, and what is said about the chosen one.
//!
//! [`super::Shelf`] owns the games and fills this in. What a click does is its too.

use std::cell::RefCell;

use cordial_shell::i18n::{fill, tr};
use libadwaita::gtk::{self, gdk, pango};
use libadwaita::prelude::*;

use super::frame;
use crate::landing::set_class;
use crate::shell_config::LauncherLayout;

pub const CSS: &str = "
.landing-games, .landing-about, .landing-cover { transition: opacity 180ms 90ms; }
.landing.open .landing-games, .landing.open .landing-about, .landing.open .landing-cover {
    opacity: 0; transition: opacity 80ms; }
.landing.open.as-sidebar .landing-games { opacity: 1; }
.landing-games list.navigation-sidebar { background: none; padding: 0; }
.landing-games list.navigation-sidebar > row { padding: 0; margin: 0; border-radius: 9px; }
/* Cut off by its end, the list has the corners there. */
.landing-games scrolledwindow.as-card { border-radius: 12px; }
.landing-games list.boxed-list { margin: 1px; }
.landing-games-title { font-size: 9.75pt; font-weight: 700; margin-bottom: 10px; }
.landing-game { padding: 8px; }
list.boxed-list .landing-game { padding: 10px 14px; }
.landing-game-art { border-radius: 6px; background: alpha(@window_fg_color, .1); }
.landing-game-name { font-size: 10.5pt; font-weight: 600; }
list.boxed-list .landing-game-name { font-size: 11.25pt; font-weight: 700; }
.landing-game-line { font-size: 9pt; }
list.boxed-list .landing-game-line { font-size: 9.75pt; }
.landing-game-time { font-size: 10.5pt; font-weight: 700; font-feature-settings: \"tnum\"; }
.landing button.landing-tile { padding: 0; border-radius: 12px; background: alpha(black, .3);
    box-shadow: 0 0 0 1px alpha(white, .2); }
.landing button.landing-tile:hover { box-shadow: 0 0 0 2px alpha(white, .7); }
.landing button.landing-tile:focus-visible { outline: 2px solid white; outline-offset: -4px; }
.landing-tiles { padding: 2px; }
.landing-tile-art { border-radius: 12px; }
.landing-cover { border-radius: 14px; background: alpha(@window_fg_color, .1); }
.landing-about-name { font-size: 42px; font-weight: 800; letter-spacing: -1px; }
.landing-about.large .landing-about-name { font-size: 64px; letter-spacing: -2px; }
.landing-about-over { font-size: 9.75pt; font-weight: 700; opacity: .75; }
.landing-about-creator, .landing-about.large .landing-about-lines { font-size: 11.25pt; }
.landing-about-lines { font-size: 9.75pt; margin-top: 8px; }
";

/// What there is to say about a game, in words.
#[derive(Default)]
pub struct Told {
    pub name: String,
    pub creator: String,
    /// How many play it now.
    pub playing: String,
    pub time: String,
    pub ago: String,
    /// The last session's delay and frame rate.
    pub ran: String,
    pub tooltip: String,
}

/// One game in the list or among the tiles.
struct Item {
    /// Which of the games it is.
    of: usize,
    widget: gtk::Widget,
    art: gtk::Picture,
    name: gtk::Label,
    line: gtk::Label,
    time: gtk::Label,
}

pub struct Others {
    layout: std::cell::Cell<LauncherLayout>,
    /// The list or the tiles.
    pub view: gtk::Box,
    title: gtk::Label,
    scroller: gtk::ScrolledWindow,
    items: RefCell<Vec<Item>>,
    /// The chosen game: its name and the lines around it, and its picture.
    pub about: gtk::Box,
    over: gtk::Label,
    /// Also what a screen reader hears of the game on Play.
    pub name: gtk::Label,
    creator: gtk::Label,
    lines: gtk::Label,
    /// For a line of the page's own, where the page shows it nowhere else.
    pub note: gtk::Box,
    pub cover: gtk::Overlay,
    art: gtk::Picture,
}

fn label(class: &str) -> gtk::Label {
    gtk::Label::builder().xalign(0.0).ellipsize(pango::EllipsizeMode::End).css_classes([class]).build()
}

impl Others {
    /// How much higher `about` would be for a game with everything to say: two lines of
    /// name and three under it. The sidebar's buttons are placed for that game, or they
    /// moved from under the pointer as another was chosen.
    pub fn about_lacks(&self, room: i32) -> i32 {
        let high = |label: &gtk::Label, room| label.measure(gtk::Orientation::Vertical, room).1;
        let lines = self.lines.text().lines().count().max(1) as i32;
        (2 * high(&self.name, -1) - high(&self.name, room)).max(0) + (3 - lines).max(0) * high(&self.lines, -1) / lines
    }

    pub fn new() -> Others {
        let title = label("landing-games-title");
        title.add_css_class("dim-label");
        title.set_label(&tr("Your games"));
        let scroller =
            gtk::ScrolledWindow::builder().propagate_natural_height(true).overflow(gtk::Overflow::Hidden).build();
        let view = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .accessible_role(gtk::AccessibleRole::Group)
            .css_classes(["landing-games"])
            .build();
        view.update_property(&[gtk::accessible::Property::Label(&tr("Games you played"))]);
        view.append(&title);
        view.append(&scroller);

        let over = label("landing-about-over");
        over.set_label(&tr("Continue"));
        let name = label("landing-about-name");
        name.set_wrap(true);
        name.set_wrap_mode(pango::WrapMode::WordChar);
        name.set_lines(2);
        let (creator, lines) = (label("landing-about-creator"), label("landing-about-lines"));
        let about = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .can_target(false)
            .css_classes(["landing-about"])
            .build();
        for line in [&over, &name, &creator, &lines] {
            about.append(line);
        }
        let note = gtk::Box::new(gtk::Orientation::Vertical, 0);
        about.append(&note);

        let art = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Cover)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        let cover = gtk::Overlay::builder()
            .child(&art)
            .overflow(gtk::Overflow::Hidden)
            .can_target(false)
            .css_classes(["landing-cover"])
            .build();
        Others {
            layout: Default::default(),
            view,
            title,
            scroller,
            items: Default::default(),
            about,
            over,
            name,
            creator,
            lines,
            note,
            cover,
            art,
        }
    }

    /// Make the widgets for so many games. `choose` is for one that is only selected,
    /// and `join` for one to play.
    pub fn build(
        &self,
        layout: LauncherLayout,
        games: usize,
        choose: impl Fn(usize) + 'static,
        join: impl Fn(usize) + Clone + 'static,
    ) {
        self.layout.set(layout);
        // GTK mirrors where a label puts its lines and not how they sit against each
        // other: right to left, a name on two lines was ragged on the side it starts.
        let justify = if self.about.direction() == gtk::TextDirection::Rtl {
            gtk::Justification::Right
        } else {
            gtk::Justification::Left
        };
        for line in [&self.name, &self.lines] {
            line.set_justify(justify);
        }
        self.title.set_visible(layout == LauncherLayout::PlayerCard);
        self.over.set_visible(layout == LauncherLayout::Backdrop);
        self.note.set_visible(layout == LauncherLayout::Backdrop);
        self.creator.set_visible(layout == LauncherLayout::Sidebar);
        set_class(&self.about, "large", layout == LauncherLayout::Backdrop);
        set_class(&self.lines, "dim-label", layout != LauncherLayout::Backdrop);
        let across = layout == LauncherLayout::Backdrop;
        let (never, automatic) = (gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        // A bar under the tiles would be over them.
        let policy = if across { (gtk::PolicyType::External, never) } else { (never, automatic) };
        self.scroller.set_policy(policy.0, policy.1);
        set_class(&self.scroller, "as-card", layout == LauncherLayout::PlayerCard);

        let mut items = Vec::new();
        let child: Option<gtk::Widget> = match layout {
            LauncherLayout::Shelf => None,
            LauncherLayout::Backdrop => {
                let tiles = gtk::Box::builder().spacing(14).css_classes(["landing-tiles"]).build();
                // The first is the one behind everything.
                for of in 1..games {
                    let item = tile(of);
                    let join = join.clone();
                    if let Some(button) = item.widget.downcast_ref::<gtk::Button>() {
                        button.connect_clicked(move |_| join(of));
                    }
                    tiles.append(&item.widget);
                    items.push(item);
                }
                super::scroll_sideways(&tiles, &self.scroller, 106.0);
                Some(tiles.upcast())
            }
            LauncherLayout::Sidebar | LauncherLayout::PlayerCard => {
                let sidebar = layout == LauncherLayout::Sidebar;
                let list = gtk::ListBox::builder()
                    .selection_mode(if sidebar { gtk::SelectionMode::Browse } else { gtk::SelectionMode::None })
                    // One click chooses here, and two or Return play it.
                    .activate_on_single_click(!sidebar)
                    .valign(gtk::Align::Start)
                    .css_classes([if sidebar { "navigation-sidebar" } else { "boxed-list" }])
                    .build();
                for of in 0..games {
                    let item = row(of, if sidebar { 38 } else { 46 });
                    item.time.set_visible(!sidebar);
                    list.append(&item.widget);
                    items.push(item);
                }
                list.connect_row_activated(move |_, row| join(row.index().max(0) as usize));
                list.connect_row_selected(move |_, row| {
                    if let Some(row) = row {
                        choose(row.index().max(0) as usize);
                    }
                });
                Some(list.upcast())
            }
        };
        self.scroller.set_child(child.as_ref());
        self.items.replace(items);
    }

    /// Every game's own widget, and which game it is.
    pub fn widgets(&self) -> Vec<(usize, gtk::Widget)> {
        self.items.borrow().iter().map(|item| (item.of, item.widget.clone())).collect()
    }

    fn list(&self) -> Option<gtk::ListBox> {
        let view = self.scroller.child()?.downcast::<gtk::Viewport>().ok()?;
        view.child()?.downcast().ok()
    }

    /// Mark the chosen game in the sidebar.
    pub fn select(&self, which: usize) {
        if let Some(list) = self.list().filter(|_| self.layout.get() == LauncherLayout::Sidebar) {
            list.select_row(list.row_at_index(which as i32).as_ref());
        }
    }

    /// Say `told` of game `of`, and in large if it is the chosen one.
    pub fn tell(&self, of: usize, chosen: bool, told: &Told) {
        let sidebar = self.layout.get() == LauncherLayout::Sidebar;
        if let Some(item) = self.items.borrow().iter().find(|item| item.of == of) {
            item.name.set_label(&told.name);
            let line = [&told.creator, &told.ago].map(String::as_str);
            item.line.set_label(&super::dotted(line.into_iter().skip(usize::from(sidebar))));
            item.time.set_label(&told.time);
            item.widget.set_tooltip_text(Some(&told.tooltip));
            let label = if sidebar { told.name.clone() } else { fill(&tr("Join {game}"), &[("game", &told.name)]) };
            item.widget.update_property(&[
                gtk::accessible::Property::Label(&label),
                gtk::accessible::Property::Description(&super::dotted(
                    [told.time.as_str(), told.ago.as_str()].into_iter(),
                )),
            ]);
        }
        if chosen {
            self.name.set_label(&told.name);
            self.creator.set_label(&told.creator);
            let played = super::dotted([told.time.as_str(), told.ago.as_str()].into_iter());
            let lines = if sidebar {
                let lines = [&told.playing, &played, &told.ran].map(String::as_str);
                lines.into_iter().filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n")
            } else {
                super::dotted([played.as_str(), told.playing.as_str()].into_iter())
            };
            self.lines.set_label(&lines);
            self.lines.set_visible(!lines.is_empty());
        }
    }

    /// The pictures of game `of`: the square one, and the wide one.
    pub fn show_picture(&self, of: usize, chosen: bool, square: Option<&gdk::Texture>, wide: Option<&gdk::Texture>) {
        if let Some(item) = self.items.borrow().iter().find(|item| item.of == of) {
            item.art.set_paintable(square.or(wide));
        }
        if chosen {
            self.art.set_paintable(wide);
        }
    }
}

fn row(of: usize, side: i32) -> Item {
    let (frame, art) = frame(side, side);
    frame.add_css_class("landing-game-art");
    let (name, line, time) = (label("landing-game-name"), label("landing-game-line"), label("landing-game-time"));
    line.add_css_class("dim-label");
    time.set_ellipsize(pango::EllipsizeMode::None);
    let words =
        gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).hexpand(true).build();
    words.append(&name);
    words.append(&line);
    let content = gtk::Box::builder().spacing(12).css_classes(["landing-game"]).build();
    content.append(&frame);
    content.append(&words);
    content.append(&time);
    let widget = gtk::ListBoxRow::builder().child(&content).build().upcast();
    Item { of, widget, art, name, line, time }
}

/// Only the picture. The words are its tooltip.
fn tile(of: usize) -> Item {
    let (frame, art) = frame(92, 92);
    frame.add_css_class("landing-tile-art");
    let button = gtk::Button::builder().child(&frame).css_classes(["landing-tile"]).build();
    let [name, line, time] = [(); 3].map(|()| gtk::Label::new(None));
    Item { of, widget: button.upcast(), art, name, line, time }
}
