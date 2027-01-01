//! The widgets the launcher page is built from.

use cordial_shell::branding::{self, Brand};
use cordial_shell::i18n::tr;
use cordial_shell::{character, version};
use libadwaita::gtk;
use libadwaita::gtk::pango;
use libadwaita::prelude::*;

use super::style::{glyph, logo_texture, Glyph};
use crate::played::Shelf;
use crate::snow::Snow;

pub(super) struct Parts {
    /// The character standing by itself, and Roblox's picture of it where 3D does not
    /// work. Only in the other layouts, like the ones below.
    pub(super) figure: character::View,
    pub(super) stand_in: gtk::Picture,
    /// The sidebar, or the card with the player's name under the character.
    pub(super) panel: gtk::Box,
    pub(super) scene: gtk::Box,
    pub(super) who: gtk::Box,
    pub(super) who_name: gtk::Label,
    pub(super) who_played: gtk::Label,
    /// Roblox without a game, where Play is for one.
    pub(super) home: gtk::Button,
    /// The logo again, solid and with the player's character on it.
    pub(super) character: character::View,
    /// The character in Frostbite's sleigh.
    pub(super) rider: character::View,
    /// Only on Frostbite days.
    pub(super) snow: Snow,
    pub(super) title: gtk::Label,
    pub(super) text: gtk::Box,
    /// The games played, and the row with the last one in its place.
    pub(super) played: Shelf,
    pub(super) roblox: gtk::Label,
    pub(super) field: gtk::Overlay,
    pub(super) join: gtk::Button,
    pub(super) entry: gtk::Text,
    pub(super) go: gtk::Button,
    pub(super) go_label: gtk::Label,
    /// What was found, scrolled when the window is too short for it.
    pub(super) result: gtk::ScrolledWindow,
    pub(super) rows: gtk::Box,
}

/// One ellipsised line of the page's text.
fn line_label(text: &str, class: &str) -> gtk::Label {
    gtk::Label::builder().label(text).xalign(0.0).ellipsize(pango::EllipsizeMode::End).css_classes([class]).build()
}

/// The name, and the lines under it: the channel, the Roblox version and the
/// profile's note.
pub(super) fn name_lines(note: &gtk::Label) -> (gtk::Label, gtk::Box, gtk::Label) {
    let title = line_label(branding::current().name(), "landing-title");
    title.add_css_class("landing-text");
    title.set_can_target(false);
    let channel = line_label(&format!("{} {}", version::channel().name(), version::VERSION), "landing-version");
    let roblox = line_label("", "landing-roblox");
    roblox.add_css_class("dim-label");
    let text = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .can_target(false)
        .css_classes(["landing-text"])
        .build();
    text.append(&channel);
    text.append(&roblox);
    note.set_max_width_chars(40);
    text.append(note);
    (title, text, roblox)
}

pub(super) fn join_and_play() -> (gtk::Button, gtk::Button, gtk::Label) {
    let content = |which: Glyph, label: &gtk::Label| {
        let content = gtk::Box::builder().spacing(10).halign(gtk::Align::Center).build();
        content.append(&glyph(which));
        content.append(label);
        content
    };
    let join = gtk::Button::builder()
        .child(&content(Glyph::Link, &gtk::Label::new(Some(&tr("Join")))))
        .css_classes(["landing-join"])
        .build();
    let go_label = gtk::Label::new(Some(&tr("Play")));
    let go = gtk::Button::builder()
        .child(&content(Glyph::Play, &go_label))
        .css_classes(["suggested-action", "landing-go"])
        .build();

    (join, go, go_label)
}

/// The bar that search and pasted links are typed into, with Join on it.
pub(super) fn search_field(join: &gtk::Button) -> (gtk::Overlay, gtk::Text) {
    let find = glyph(Glyph::Find);
    find.add_css_class("landing-find");
    find.set_halign(gtk::Align::Start);
    find.set_margin_start(23);
    find.set_can_target(false);
    let entry = gtk::Text::builder()
        .placeholder_text(tr("Search games or paste a link"))
        .can_focus(false)
        .can_target(false)
        .margin_start(54)
        .css_classes(["landing-entry"])
        .build();
    entry.update_property(&[gtk::accessible::Property::Label(&tr("Game name, link or place ID"))]);
    // The bar starts closed, and `set_open` only speaks up on a change.
    entry.update_state(&[gtk::accessible::State::Hidden(true)]);
    let field = gtk::Overlay::builder()
        .child(&gtk::Box::new(gtk::Orientation::Horizontal, 0))
        .overflow(gtk::Overflow::Hidden)
        .css_classes(["landing-field"])
        .build();
    field.add_overlay(&find);
    field.add_overlay(&entry);
    field.add_overlay(join);
    (field, entry)
}

pub(super) fn search_results() -> (gtk::ScrolledWindow, gtk::Box) {
    let rows = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .valign(gtk::Align::Start)
        .css_classes(["landing-rows"])
        .build();
    let result = gtk::ScrolledWindow::builder()
        .child(&rows)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .can_target(false)
        // Or it is a stop for Tab that nobody can see.
        .can_focus(false)
        .css_classes(["landing-result"])
        .build();
    (result, rows)
}

/// The sidebar, or the card with the player's name under the character: the
/// panel, its scene, the name box and its two lines.
pub(super) fn player_panel() -> (gtk::Box, gtk::Box, gtk::Box, gtk::Label, gtk::Label) {
    // The logo again, large and faint behind the character.
    let faint = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::Cover)
        .accessible_role(gtk::AccessibleRole::Presentation)
        .opacity(0.35)
        .hexpand(true)
        .vexpand(true)
        .build();
    if let Ok(logo) = logo_texture(720) {
        faint.set_paintable(Some(&logo));
    }
    let scene = gtk::Box::builder().css_classes(["landing-scene"]).build();
    if branding::current() == Brand::Frostbite {
        scene.add_css_class("frostbite");
    }
    scene.append(&faint);
    let (who_name, who_played) = (line_label("", "landing-who-name"), line_label("", "landing-who-played"));
    who_played.add_css_class("dim-label");
    let who = gtk::Box::builder().orientation(gtk::Orientation::Vertical).css_classes(["landing-who"]).build();
    who.append(&who_name);
    who.append(&who_played);
    let panel = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .overflow(gtk::Overflow::Hidden)
        .can_target(false)
        .css_classes(["landing-panel"])
        .build();
    panel.append(&scene);
    panel.append(&who);
    (panel, scene, who, who_name, who_played)
}

pub(super) fn row_content(
    icon: Option<gtk::Widget>,
    name: &str,
    about: &impl IsA<gtk::Widget>,
    side: Option<&str>,
) -> gtk::Box {
    let place = gtk::CenterBox::builder()
        .valign(gtk::Align::Center)
        .overflow(gtk::Overflow::Hidden)
        .css_classes(["landing-place"])
        .build();
    place.set_center_widget(icon.as_ref());
    let name = gtk::Label::builder().label(name).xalign(0.0).ellipsize(pango::EllipsizeMode::End).build();
    let lines =
        gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).hexpand(true).build();
    lines.append(&name);
    lines.append(about);
    let content = gtk::Box::builder().spacing(15).build();
    content.append(&place);
    content.append(&lines);
    if let Some(side) = side {
        content.append(&dim(side));
    }
    content
}

/// A label that gives way. One that does not makes its row, and so the whole
/// page, wider than a narrow window, which then cuts off the right-hand side.
pub(super) fn short(text: &str) -> gtk::Label {
    gtk::Label::builder().label(text).ellipsize(pango::EllipsizeMode::End).build()
}

pub(super) fn dim(text: &str) -> gtk::Label {
    gtk::Label::builder().label(text).xalign(0.0).css_classes(["landing-dim"]).build()
}
