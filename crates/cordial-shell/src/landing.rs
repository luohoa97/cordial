//! The launcher's page: the logo, what is installed, Play and Join, and the games
//! played before.
//!
//! **Join is one widget that changes size.** The pill grows into the text field
//! and Play slides to its right end, so nothing is swapped in the middle of the
//! motion. That needs every child placed from one number, which is what [`Page`]
//! is for: [`Layout::at`] is the whole of the geometry and has no GTK in it. For the
//! same reason all of its layouts are the same widgets in other places, so a
//! window made smaller keeps its focus and what was typed. Settings chooses between
//! them, and a small window has the pocket whatever that says.
//!
//! Both buttons only activate `win.launch` and `win.join`. What those mean, and
//! refusing when they cannot be done, stays in `window.rs`.

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use cordial_shell::branding::{self, Brand};
use cordial_shell::character;
use cordial_shell::play_history::{self, Played};
use cordial_shell::{profile, version};
use cordial_update::store;
use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::gtk::{cairo, gdk, gio, glib, graphene, gsk, pango};
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use crate::avatar_3d;
use crate::browser_account;
use crate::deep_link::{self, Pasted};
use crate::game_search::{self, Asker, Failed, Game};
use crate::played::{self, Shelf};
use crate::shell_config::{LauncherLayout, ShellConfig};
use crate::sleigh::{self, Sleigh};

mod layout;
mod others;

use layout::{Layout, Rect, Wants};

/// How long the bar takes to open. The CSS below repeats it for the corners.
const MOTION_MS: u32 = 300;

/// The most played games above what the search finds.
const MOST_PLAYED: usize = 3;

/// How long the typing has to pause before the search is asked. Roblox takes four
/// searches a second and refuses the rest, and 200 ms was five.
const PAUSE: Duration = Duration::from_millis(300);

/// Points rather than pixels, so the desktop's text scaling reaches them. The
/// name is the exception: it can be read at any setting, and at twice the size
/// it was cut short or ran over the logo in a narrow window. A small window has it
/// smaller, which [`Layout`] does: a class of its own would be another size to
/// measure, and with it another layout to choose.
///
/// Every colour is one of Adwaita's own names, so light, dark and the system's
/// accent need no second sheet.
///
/// The focus ring is inside the button and in its label's colour. Adwaita's is
/// half the accent, which vanishes on a button that is the accent.
const CSS: &str = "
.landing-title { font-size: 64px; font-weight: 800; letter-spacing: -2px; }
.landing-version { font-size: 11.25pt; }
.landing-roblox { font-size: 9.75pt; }
.landing-text { transition: opacity 140ms; }
.landing.open .landing-text { opacity: 0; transition: opacity 50ms; }
.landing-field { background: alpha(@window_fg_color, .1); border-radius: 23px;
    transition: border-radius 300ms cubic-bezier(.2,.85,.25,1); }
.landing.open .landing-field { border-radius: 12px; box-shadow: inset 0 0 0 2px alpha(@accent_color, .5); }
.landing button { font-size: 11.25pt; }
button.landing-go:focus-visible, button.landing-join:focus-visible { outline: 2px solid currentColor; outline-offset: -5px; }
button.landing-join { background: none; border-radius: 23px; padding: 0 23px; transition: opacity 100ms; }
button.landing-join:hover { background: alpha(@window_fg_color, .05); }
.landing.open button.landing-join { opacity: 0; }
.landing-find, .landing-entry { opacity: 0; transition: opacity 160ms 90ms; }
.landing.open .landing-find, .landing.open .landing-entry { opacity: 1; }
.landing-entry { font-size: 13.5pt; }
.landing-entry > placeholder { opacity: .72; }
button.landing-go { border-radius: 23px; padding: 0 18px;
    transition: border-radius 300ms cubic-bezier(.2,.85,.25,1), opacity 150ms; }
.landing.open button.landing-go { border-radius: 9px; }
.landing-result { opacity: 0; transition: opacity 120ms; }
.landing.open .landing-result { opacity: 1; transition: opacity 180ms 130ms; }
/* A pointer that moves selects the row, so a hovered one must not look selected too. */
.landing-result button { background: none; padding: 9px 14px 9px 10px; border-radius: 9px; font-weight: 500; }
.landing-result button.selected { background: alpha(@window_fg_color, .1); }
.landing-rows { transition: opacity 120ms; }
.landing-rows.waiting { opacity: .45; }
button.landing-go.idle { opacity: .5; }
.landing-place { min-width: 44px; min-height: 44px; border-radius: 6px; background: alpha(@window_fg_color, .1); }
.landing-dim { font-size: 9.75pt; font-weight: 400; opacity: .72; }
.landing-more { margin-top: 8px; }
.landing-more title { margin-left: 10px; font-size: 9pt; opacity: .6; }
.landing-more title:hover { opacity: 1; }
.landing-more title > expander { margin-right: 6px; }
/* Dimmed, but the reason has to be readable. */
.landing-more button:disabled { filter: none; opacity: .7; }
/* The other layouts. What is on the sidebar stays there beside the open bar. */
.landing.open.as-sidebar .landing-text { opacity: 1; }
.landing button.landing-home { border-radius: 23px; padding: 0 23px; background: alpha(@window_fg_color, .1);
    transition: opacity 180ms 90ms; }
.landing button.landing-home:hover { background: alpha(@window_fg_color, .15); }
.landing button.landing-home:focus-visible { outline: 2px solid currentColor; outline-offset: -5px; }
.landing.open button.landing-home { opacity: 0; transition: opacity 80ms; }
.landing-figure { transition: opacity 180ms 90ms; }
.landing.open:not(.as-player-card) .landing-figure { opacity: 0; transition: opacity 80ms; }
.landing-panel.as-sidebar { color: @sidebar_fg_color; background: @sidebar_bg_color;
    border-right: 1px solid alpha(@window_fg_color, .1); }
.landing-panel.as-sidebar:dir(rtl) { border-right: none; border-left: 1px solid alpha(@window_fg_color, .1); }
.landing-panel.as-player-card { border-radius: 20px; color: @card_fg_color; background: @card_bg_color;
    box-shadow: 0 0 0 1px alpha(@window_fg_color, .09), 0 1px 3px alpha(black, .3); }
.landing-panel.as-player-card .landing-scene {
    background: linear-gradient(170deg, #ff7a18, mix(@window_bg_color, #f0561f, .45)); }
.landing-panel.as-player-card .landing-scene.frostbite {
    background: linear-gradient(170deg, #0a7cf0, mix(@window_bg_color, #006ae0, .55)); }
.landing-who { padding: 16px 22px 18px; }
.landing-who-name { font-size: 24pt; font-weight: 800; letter-spacing: -.8px; }
.landing-who-played { font-size: 9.75pt; }
.landing.as-backdrop .landing-about.large.narrow .landing-about-name { font-size: 46px; letter-spacing: -1px; }
/* The three lines under the creator ran into each other at their own height. */
.landing.as-sidebar .landing-about-lines { line-height: 1.35; }
/* A list that goes on fades out where it is cut, or the row there reads as cut off by mistake. */
.landing-games scrolledwindow undershoot.top, .landing-games scrolledwindow undershoot.bottom {
    min-height: 44px; box-shadow: none; }
.landing-games scrolledwindow undershoot.top {
    background: linear-gradient(to bottom, @window_bg_color, alpha(@window_bg_color, 0)); }
.landing-games scrolledwindow undershoot.bottom {
    background: linear-gradient(to top, @window_bg_color, alpha(@window_bg_color, 0)); }
.landing.as-sidebar .landing-games scrolledwindow undershoot.top {
    background: linear-gradient(to bottom, @sidebar_bg_color, alpha(@sidebar_bg_color, 0)); }
.landing.as-sidebar .landing-games scrolledwindow undershoot.bottom {
    background: linear-gradient(to top, @sidebar_bg_color, alpha(@sidebar_bg_color, 0)); }
/* On a dark picture, whatever the desktop's colours are. */
.over-picture .launcher-bar, .landing.as-backdrop { color: white; }
.landing.as-backdrop .landing-field { background: alpha(white, .17); }
.landing.as-backdrop button.landing-home { background: alpha(white, .17); }
.landing.as-backdrop button.landing-home:hover { background: alpha(white, .24); }
.landing.as-backdrop button.landing-join:hover { background: alpha(white, .07); }
.landing.as-backdrop .landing-result button.selected, .landing.as-backdrop .landing-place { background: alpha(white, .15); }
";

/// The class for each of the other layouts, on the page while it has that one.
const CLASSES: [(LauncherLayout, &str); 3] = [
    (LauncherLayout::Sidebar, "as-sidebar"),
    (LauncherLayout::Backdrop, "as-backdrop"),
    (LauncherLayout::PlayerCard, "as-player-card"),
];

/// Put `class` on `widget`, or take it off.
pub fn set_class(widget: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}

/// The application icon's artwork, from the numbers in its SVG.
///
/// Drawn rather than loaded: an icon looked up by name is a full page of
/// "missing image" when Cordial runs from a build directory, and this is a few
/// fills. It also stays sharp at any window size and scale.
fn draw_art(cr: &cairo::Context, size: f64) -> Result<(), cairo::Error> {
    let box_at = |x: f64, y: f64, w: f64, h: f64, r: f64| {
        use std::f64::consts::{FRAC_PI_2, PI};
        cr.new_sub_path();
        cr.arc(x + w - r, y + r, r, -FRAC_PI_2, 0.0);
        cr.arc(x + w - r, y + h - r, r, 0.0, FRAC_PI_2);
        cr.arc(x + r, y + h - r, r, FRAC_PI_2, PI);
        cr.arc(x + r, y + r, r, PI, PI + FRAC_PI_2);
        cr.close_path();
    };
    let tilt = |on: bool| {
        cr.translate(340.0, 240.0);
        cr.rotate(if on { character::TILT } else { -character::TILT }.to_radians());
        cr.translate(-340.0, -240.0);
    };
    cr.scale(size / 380.0, size / 380.0);
    cr.translate(-150.0, -50.0);
    cr.push_group();
    tilt(true);
    box_at(190.0, 90.0, 300.0, 300.0, 40.0);
    // The gradients run along the page and not along the tilted square.
    tilt(false);
    let gradient = cairo::LinearGradient::new(140.0, 40.0, 540.0, 440.0);
    for (at, [r, g, b]) in [0.0, 0.45, 1.0].into_iter().zip(character::stops(branding::current())) {
        gradient.add_color_stop_rgb(at, r, g, b);
    }
    cr.set_source(&gradient)?;
    cr.fill_preserve()?;
    let sheen = cairo::LinearGradient::new(140.0, 40.0, 380.0, 440.0);
    sheen.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.26);
    sheen.add_color_stop_rgba(0.6, 1.0, 1.0, 1.0, 0.0);
    cr.set_source(&sheen)?;
    cr.fill()?;
    tilt(true);
    cr.set_operator(cairo::Operator::DestOut);
    cr.set_source_rgb(0.0, 0.0, 0.0);
    cr.rectangle(150.0, 228.0, 380.0, 24.0);
    cr.fill()?;
    box_at(290.0, 190.0, 100.0, 100.0, 18.0);
    cr.fill()?;
    cr.pop_group_to_source()?;
    cr.paint()
}

/// The least time between two drawings of the logo while the window is resized.
const REDRAW: Duration = Duration::from_millis(150);

/// Whether a logo drawn at one size can stand in for one at the other. A window
/// being maximised is a larger step, and would be blurred.
fn is_near(drawn: i32, pixels: i32) -> bool {
    drawn.abs_diff(pixels) * 20 <= pixels.unsigned_abs()
}

fn logo_texture(pixels: i32) -> Result<gdk::Texture, Box<dyn std::error::Error>> {
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, pixels, pixels)?;
    draw_art(&cairo::Context::new(&surface)?, f64::from(pixels))?;
    let stride = surface.stride() as usize;
    let bytes = glib::Bytes::from(&*surface.data()?);
    // Cairo's ARGB32 is a native-endian word, which this names on both x86-64
    // and ARM64.
    Ok(gdk::MemoryTexture::new(pixels, pixels, gdk::MemoryFormat::B8g8r8a8Premultiplied, &bytes, stride).upcast())
}

/// The launcher's own icons, on a 16 pixel grid: the page's and the main menu's.
///
/// Not themed ones: Breeze and Adwaita draw the same names so differently that
/// the page would be a different design on each desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    Play,
    Link,
    Find,
    /// Roblox's badge for a creator it has checked.
    Verified,
    Menu,
}

pub fn glyph(which: Glyph) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder()
        .content_width(16)
        .content_height(16)
        .valign(gtk::Align::Center)
        .accessible_role(gtk::AccessibleRole::Presentation)
        .build();
    area.set_draw_func(move |area, cr, width, _| {
        cr.scale(f64::from(width) / 16.0, f64::from(width) / 16.0);
        cr.set_source_color(&WidgetExt::color(area));
        cr.set_line_width(1.5);
        cr.set_line_cap(cairo::LineCap::Round);
        cr.set_line_join(cairo::LineJoin::Round);
        match which {
            Glyph::Play => {
                cr.move_to(4.75, 3.25);
                cr.line_to(12.5, 8.0);
                cr.line_to(4.75, 12.75);
                cr.close_path();
                let _ = cr.fill_preserve();
            }
            Glyph::Find => {
                cr.arc(7.0, 7.0, 4.5, 0.0, std::f64::consts::TAU);
                cr.move_to(10.5, 10.5);
                cr.line_to(14.0, 14.0);
            }
            Glyph::Verified => {
                cr.push_group();
                cr.arc(8.0, 8.0, 8.0, 0.0, std::f64::consts::TAU);
                let _ = cr.fill();
                cr.set_operator(cairo::Operator::DestOut);
                cr.set_line_width(2.0);
                cr.move_to(4.4, 8.3);
                cr.line_to(6.9, 10.8);
                cr.line_to(11.6, 5.6);
                let _ = cr.stroke();
                let _ = cr.pop_group_to_source();
                let _ = cr.paint();
            }
            Glyph::Menu => {
                cr.set_line_width(2.0);
                for y in [4.0, 8.0, 12.0] {
                    cr.move_to(2.5, y);
                    cr.line_to(13.5, y);
                }
            }
            Glyph::Link => {
                cr.move_to(6.5, 9.5);
                cr.line_to(9.5, 6.5);
                // Two open links of a chain, the second the first turned round.
                for turn in [0.0, std::f64::consts::PI] {
                    cr.translate(8.0, 8.0);
                    cr.rotate(turn);
                    cr.translate(-8.0, -8.0);
                    cr.move_to(7.5, 4.5);
                    cr.line_to(8.8, 3.2);
                    cr.curve_to(9.9, 2.1, 11.7, 2.1, 12.8, 3.2);
                    cr.curve_to(13.9, 4.3, 13.9, 6.1, 12.8, 7.2);
                    cr.line_to(11.5, 8.5);
                }
            }
        }
        let _ = cr.stroke();
    });
    area
}

/// The size the picture behind everything is blurred in. It is stretched over the
/// window, and what is blurred has no detail to lose.
const BLURRED: (f32, f32) = (480.0, 270.0);

/// `picture` blurred and darkened, once, or every frame of the character in front of it
/// would do it again.
fn blurred(picture: &gdk::Texture, renderer: &gsk::Renderer) -> Option<gdk::Texture> {
    let (w, h) = BLURRED;
    let whole = graphene::Rect::new(0.0, 0.0, w, h);
    let snapshot = gtk::Snapshot::new();
    snapshot.push_clip(&whole);
    snapshot.push_blur(3.5);
    // Its edge blurs into nothing, and is left outside.
    snapshot.append_texture(picture, &graphene::Rect::new(-10.0, -10.0, w + 20.0, h + 20.0));
    snapshot.pop();
    snapshot.append_color(&gdk::RGBA::new(0.0, 0.0, 0.0, 0.38), &whole);
    snapshot.pop();
    Some(renderer.render_texture(snapshot.to_node()?, Some(&whole)))
}

struct Parts {
    /// The character standing by itself, and Roblox's picture of it where 3D does not
    /// work. Only in the other layouts, like the ones below.
    figure: character::View,
    stand_in: gtk::Picture,
    /// The sidebar, or the card with the player's name under the character.
    panel: gtk::Box,
    scene: gtk::Box,
    who: gtk::Box,
    who_name: gtk::Label,
    who_played: gtk::Label,
    /// Roblox without a game, where Play is for one.
    home: gtk::Button,
    /// The logo again, solid and with the player's character on it.
    character: character::View,
    /// The character in Frostbite's sleigh.
    rider: character::View,
    title: gtk::Label,
    text: gtk::Box,
    /// The games played, and the row with the last one in its place.
    played: Shelf,
    roblox: gtk::Label,
    field: gtk::Overlay,
    join: gtk::Button,
    entry: gtk::Text,
    go: gtk::Button,
    go_label: gtk::Label,
    /// What was found, scrolled when the window is too short for it.
    result: gtk::ScrolledWindow,
    rows: gtk::Box,
}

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
        /// The logo at `size`, drawn again only when that or the scale changes.
        ///
        /// A texture and not a `GtkDrawingArea`, whose cairo drawing GSK repeats
        /// on the CPU for every frame of the bar sliding.
        ///
        /// Drawing it takes 9 ms at 1080 pixels and 30 ms at twice that, too long for
        /// every step of a window being resized. Those show the last one stretched by up to
        /// 5% until [`REDRAW`] is over.
        pub(super) fn logo(&self, size: f64) -> Option<gdk::Texture> {
            let scale = self.obj().native().and_then(|n| n.surface()).map_or(1.0, |s| s.scale());
            let pixels = (size * scale).ceil() as i32;
            if let Some((drawn, texture)) = self.logo.borrow().as_ref() {
                if *drawn == pixels || self.logo_waits.get() && is_near(*drawn, pixels) {
                    return Some(texture.clone());
                }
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
            let sleigh_at = self.logo_at.get().filter(|_| other.is_none()).map(|logo| sleigh::on_logo(&logo));
            let mut next = self.obj().first_child();
            while let Some(child) = next {
                self.obj().snapshot_child(&child, snapshot);
                // On the solid logo and around its rider, but under the text.
                if let (Some(p), Some(sleigh), Some(at)) = (self.parts.get(), &*sleigh, sleigh_at) {
                    if child == p.character {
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

/// One ellipsised line of the page's text.
fn line_label(text: &str, class: &str) -> gtk::Label {
    gtk::Label::builder().label(text).xalign(0.0).ellipsize(pango::EllipsizeMode::End).css_classes([class]).build()
}

/// The name, and the lines under it: the channel, the Roblox version and the
/// profile's note.
fn name_lines(note: &gtk::Label) -> (gtk::Label, gtk::Box, gtk::Label) {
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

fn join_and_play() -> (gtk::Button, gtk::Button, gtk::Label) {
    let content = |which: Glyph, label: &gtk::Label| {
        let content = gtk::Box::builder().spacing(10).halign(gtk::Align::Center).build();
        content.append(&glyph(which));
        content.append(label);
        content
    };
    let join = gtk::Button::builder()
        .child(&content(Glyph::Link, &gtk::Label::new(Some("Join"))))
        .css_classes(["landing-join"])
        .build();
    let go_label = gtk::Label::new(Some("Play"));
    let go = gtk::Button::builder()
        .child(&content(Glyph::Play, &go_label))
        .css_classes(["suggested-action", "landing-go"])
        .build();

    (join, go, go_label)
}

/// The bar that search and pasted links are typed into, with Join on it.
fn search_field(join: &gtk::Button) -> (gtk::Overlay, gtk::Text) {
    let find = glyph(Glyph::Find);
    find.add_css_class("landing-find");
    find.set_halign(gtk::Align::Start);
    find.set_margin_start(23);
    find.set_can_target(false);
    let entry = gtk::Text::builder()
        .placeholder_text("Search games or paste a link")
        .can_focus(false)
        .can_target(false)
        .margin_start(54)
        .margin_end(130)
        .css_classes(["landing-entry"])
        .build();
    entry.update_property(&[gtk::accessible::Property::Label("Game name, link or place ID")]);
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

fn search_results() -> (gtk::ScrolledWindow, gtk::Box) {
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
fn player_panel() -> (gtk::Box, gtk::Box, gtk::Box, gtk::Label, gtk::Label) {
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

impl Page {
    /// `note` is the profile's caption, hidden unless it has something to say
    /// that changes what Play does. See `profile_switcher`.
    pub fn new(note: &gtk::Label, config: Rc<RefCell<ShellConfig>>) -> Page {
        let page: Page = glib::Object::new();
        let _ = page.imp().config.set(config);
        page.add_css_class("landing");
        page.set_overflow(gtk::Overflow::Hidden);

        let css = gtk::CssProvider::new();
        css.load_from_string(&[CSS, played::CSS, played::OTHERS_CSS].concat());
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
        let character = character::View::new(character::Scene::Logo(branding::current()), crate::live::any_running);
        let rider = character::View::new(character::Scene::Sleigh, crate::live::any_running);
        let figure = character::View::new(character::Scene::Standing, crate::live::any_running);
        figure.add_css_class("landing-figure");
        let stand_in = gtk::Picture::builder()
            .can_target(false)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .css_classes(["landing-figure"])
            .build();

        let (panel, scene, who, who_name, who_played) = player_panel();
        let home = gtk::Button::builder()
            .label("Home")
            .tooltip_text("Open Roblox without joining a game")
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
    /// window does not have. Not the config's own: Settings writes that while it is
    /// still open, and a resize then had the new places with the old lists.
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

    /// The player's own character on the logo: in Frostbite's sleigh, which is empty
    /// until there is one, or on the everyday logo. Everything stays flat where 3D is
    /// not wanted, and then nobody is on the everyday logo.
    fn show_player(&self) {
        let imp = self.imp();
        let in_sleigh = branding::current() == Brand::Frostbite;
        let saving = imp.power.get().is_some_and(|power| power.is_power_saver_enabled());
        let solid = self.config().borrow().logo_3d && self.settings().is_gtk_enable_animations() && !saving;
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
    fn show_picture(&self) {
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
                    None => "Not signed in".into(),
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
    fn asker(&self) -> Option<Arc<Asker>> {
        let dir = profile::dir(&self.config().borrow().profile).ok()?;
        let mut asker = self.imp().asker.borrow_mut();
        if asker.as_ref().is_none_or(|asker| asker.dir != dir) {
            if let Some(old) = asker.replace(Arc::new(Asker::new(dir))) {
                old.cancel();
            }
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
        // corrected in place rather than retyped. Closed first, because a
        // dialog the join raises gives the focus back to whatever had it, and a
        // closed bar cannot take it.
        if deep_link::from_pasted(&text).is_ok() {
            self.collapse();
        }
        let _ = self.activate_action("win.join", Some(&text.to_variant()));
    }

    fn typed(&self) {
        let p = self.parts();
        let edit = self.imp().edit.get() + 1;
        self.imp().edit.set(edit);
        let text = p.entry.text();
        let text = text.trim();
        p.go_label.set_text(if text.is_empty() { "Play" } else { "Join" });
        if text.is_empty() {
            self.clear_rows();
        } else if let Ok(pasted) = deep_link::from_pasted(text) {
            let (name, about) = describe_join(text, &pasted);
            self.clear_rows();
            let content = row_content(Some(glyph(Glyph::Link).upcast()), &name, &dim(about), None);
            self.add_row(&p.rows, &content, Some(text.to_owned()), name);
            self.select(Some(0));
        } else if is_link(text) {
            self.say("Not searched: this looks like a link or a code. Paste a whole game link or a place ID");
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
                    return page.note(match failed {
                        Failed::Vpn => "This profile's VPN check did not pass, so nothing was searched",
                        Failed::Busy(_) | Failed::Checking | Failed::NoAnswer => {
                            "Roblox's search did not answer. A game link or place ID still works"
                        }
                    });
                }
            };
            if games.is_empty() {
                return page.say("No games found");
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
    fn played(&self, query: &str) -> Vec<Game> {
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
    fn selected(&self) -> Option<String> {
        let imp = self.imp();
        imp.selected.get().and_then(|i| imp.found.borrow().get(i).map(|(_, join, _)| join.clone()))
    }

    /// The row that joins `selected` stays selected, wherever it is now.
    fn show_games(&self, games: &[Game], selected: Option<&str>) {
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
    fn complete(&self, games: &[Game]) {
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
            .label(format!("{} not available", games.len()))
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

    fn about_game(&self, game: &Game) -> gtk::Box {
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
            badge.update_property(&[gtk::accessible::Property::Label("Verified")]);
            about.append(&badge);
        }
        if let Some(liked) = game.liked {
            let dot = if game.creator.is_empty() { "" } else { "·  " };
            about.append(&short(&format!("{dot}{liked}% liked")));
        }
        if let Some(seconds) = self.seconds_played(game.universe) {
            let dot = if about.first_child().is_none() { "" } else { "·  " };
            about.append(&short(&format!("{dot}{} played", play_history::time_played(seconds))));
        }
        let side = game.unavailable.map(str::to_owned).or_else(|| game.players.map(played::playing));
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
    fn note(&self, what: &str) {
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

    fn clear_rows(&self) {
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
    fn add_row(&self, into: &gtk::Box, content: &gtk::Box, join: Option<String>, name: String) {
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

    /// Dim the button while pressing it would do nothing.
    ///
    /// Not `set_sensitive`, which would take the focus from it at every pause in
    /// the typing.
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
async fn patiently<A, P>(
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

fn row_content(icon: Option<gtk::Widget>, name: &str, about: &impl IsA<gtk::Widget>, side: Option<&str>) -> gtk::Box {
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
fn short(text: &str) -> gtk::Label {
    gtk::Label::builder().label(text).ellipsize(pango::EllipsizeMode::End).build()
}

fn dim(text: &str) -> gtk::Label {
    gtk::Label::builder().label(text).xalign(0.0).css_classes(["landing-dim"]).build()
}

/// Whether `text` is somebody's link rather than a game's name, readable or not.
///
/// A link is never sent to the search: it may carry a private server's code. Nor
/// is what may be such a code alone, a long run of digits or of digits and letters.
fn is_link(text: &str) -> bool {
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
fn describe_join(text: &str, pasted: &Pasted) -> (String, &'static str) {
    match (pasted.place_id, pasted.private_server) {
        (Some(place), true) => (format!("Place {place}"), "Private server, from your link"),
        (Some(place), false) if text.bytes().all(|b| b.is_ascii_digit()) => (format!("Place {place}"), "From its ID"),
        (Some(place), false) => (format!("Place {place}"), "From your link"),
        (None, _) => ("Roblox link".into(), "Opens in the game it names"),
    }
}

/// The third line: which Roblox Play starts, and when Cordial got it.
fn roblox_line(config: &ShellConfig) -> String {
    // Decided in the order `window.rs` decides what to launch.
    let vr = config.game_runtime.as_deref() == Some(crate::runtime_versions::ANDROID_VR_ID);
    if !vr {
        if crate::launch::effective_runtime(config.game_runtime.as_deref()) == Some("rosemary") {
            return match cordial_update::rosemary::current_version(&cordial_update::rosemary::root()) {
                Some(v) => format!("Rosemary {v}"),
                None => "Rosemary".into(),
            };
        }
        if crate::install::override_apk().is_some() {
            return "Roblox from CORDIAL_APK".into();
        }
    }
    let dir: Option<PathBuf> = profile::dir(&config.profile).ok();
    let entry = if vr { cordial_update::quest::current() } else { crate::install::selected(dir.as_deref()) };
    let Some(entry) = entry else {
        // A pin to a build that is gone is not an empty store.
        return match dir.as_deref().and_then(profile::pinned_version) {
            _ if vr => "No Quest build imported yet".into(),
            Some(pin) => format!("Roblox {pin} is not downloaded"),
            None => "Roblox is not downloaded yet".into(),
        };
    };
    // When Cordial filed it, not when Roblox built it: every entry in the
    // archive is dated 1981.
    let filed = entry
        .provenance
        .and_then(|p| p.at)
        .and_then(|at| glib::DateTime::from_unix_local(i64::try_from(at).ok()?).ok())
        .and_then(|d| d.format("%-d %b %Y").ok());
    with_date(&entry.version, filed.as_deref())
}

/// The time in every game together, and how many there were.
fn all_played(games: &[Played]) -> String {
    let seconds = games.iter().map(|game| game.seconds).fold(0, u64::saturating_add);
    match games.len() {
        0 => "No games played yet".into(),
        1 => format!("{} played  ·  1 game", play_history::time_played(seconds)),
        n => format!("{} played  ·  {n} games", play_history::time_played(seconds)),
    }
}

/// `2.749.0.1427` as `2.749`, which is what people call it.
fn with_date(version: &str, date: Option<&str>) -> String {
    let short = version.split('.').take(2).collect::<Vec<_>>().join(".");
    match date {
        Some(date) => format!("Roblox {short}  ·  updated {date}"),
        None => format!("Roblox {short}"),
    }
}

/// What `load` finds for who `user` says is signed in, unless that is somebody else
/// or nobody once it is done: it can take a while, and [`Page::look_again`] cannot
/// take away what is not there yet.
fn for_the_same<T>(user: impl Fn() -> Option<u64>, load: impl FnOnce(u64) -> Option<T>) -> Option<(u64, T)> {
    let asked = user()?;
    let found = load(asked)?;
    (user() == Some(asked)).then_some((asked, found))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_roblox_line_is_short_and_dated_only_when_that_is_known() {
        assert_eq!(with_date("2.749.0.1427", Some("16 Dec 2026")), "Roblox 2.749  ·  updated 16 Dec 2026");
        assert_eq!(with_date("2.749.0.1427", None), "Roblox 2.749");
    }

    #[test]
    fn the_time_played_is_every_games_together() {
        let game = |seconds| Played { seconds, ..Default::default() };
        assert_eq!(all_played(&[]), "No games played yet");
        assert_eq!(all_played(&[game(2700)]), "45 min played  ·  1 game");
        assert_eq!(all_played(&[game(2700), game(36_900)]), "11 h played  ·  2 games");
    }

    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn resizing_does_not_draw_the_logo_at_every_step_and_ends_sharp() {
        adw::init().unwrap();
        let page = Page::new(&gtk::Label::new(None), Rc::default());
        let drawn = || page.imp().logo.borrow().as_ref().map(|(pixels, _)| *pixels);
        let logo = |size: f64| page.imp().logo(size).unwrap();
        let first = logo(1000.0);
        assert_eq!(logo(1003.0), first);
        assert_eq!(logo(960.0), first);
        assert_eq!(drawn(), Some(1000));
        // Maximised.
        logo(1500.0);
        assert_eq!(drawn(), Some(1500));
        let started = std::time::Instant::now();
        while page.imp().logo_waits.get() {
            assert!(started.elapsed() < Duration::from_secs(10));
            glib::MainContext::default().iteration(false);
        }
        logo(1503.0);
        assert_eq!(drawn(), Some(1503));
    }

    #[test]
    fn a_character_is_not_shown_for_somebody_who_left_meanwhile() {
        let signed_in = Cell::new(Some(1));
        let load = |then| {
            for_the_same(
                || signed_in.get(),
                |user| {
                    signed_in.set(then);
                    Some(user * 10)
                },
            )
        };
        assert_eq!(load(Some(1)), Some((1, 10)));
        assert_eq!(load(Some(2)), None);
        assert_eq!(load(None), None);
        assert_eq!(load(Some(1)), None);
    }

    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn signing_out_takes_the_character_off_the_logo() {
        // On a Frostbite day the solid logo stays, with nobody on it.
        std::env::set_var(branding::BRAND_ENV, "cordial");
        adw::init().unwrap();
        let page = Page::new(&gtk::Label::new(None), Rc::default());
        let dir = profile::dir(&page.config().borrow().profile).unwrap();
        // As if somebody's were there. Nobody is signed in on this profile.
        page.imp().player_of.replace(Some((dir, true, LauncherLayout::Shelf)));
        page.imp().user.set(Some(156));
        page.parts().character.set_visible(true);
        page.look_again();
        let started = std::time::Instant::now();
        while page.parts().character.get_visible() {
            assert!(started.elapsed() < Duration::from_secs(10));
            glib::MainContext::default().iteration(false);
        }
        assert_eq!(page.imp().user.get(), None);
    }

    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn a_row_stays_the_same_button_when_its_creator_arrives() {
        adw::init().unwrap();
        let page = Page::new(&gtk::Label::new(None), Rc::default());
        // Closed, the list is not a stop for Tab.
        assert!(!page.parts().result.can_focus());
        let game = Game { universe: 1, place: 10, name: "A game".into(), ..Default::default() };
        page.expand("a");
        assert!(page.parts().result.can_focus());
        page.show_games(std::slice::from_ref(&game), None);
        let row = page.imp().found.borrow()[0].0.clone();
        let before = row.child();
        page.complete(&[Game { creator: "Somebody".into(), ..game }]);
        assert!(row.parent().is_some(), "a click that began on it would be lost");
        assert_eq!(page.imp().found.borrow()[0].0, row);
        assert_ne!(row.child(), before);
    }

    /// A row that needs more than the window has makes the page wider than it,
    /// and the number of players and the Join button go off the edge.
    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn a_found_game_fits_a_narrow_window() {
        adw::init().unwrap();
        let page = Page::new(&gtk::Label::new(None), Rc::default());
        let game = Game {
            creator: "A studio with rather a long name".into(),
            verified: true,
            liked: Some(100),
            players: Some(1_234_567),
            universe: 1,
            name: "A game with rather a long name as well".into(),
            ..Default::default()
        };
        page.imp().history.replace(vec![Played { universe: 1, seconds: 360_000, ..Default::default() }]);
        let row = page.about_game(&game);
        let needs = row.measure(gtk::Orientation::Horizontal, -1).0;
        assert!(needs <= 260, "{needs}");
    }

    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn the_focus_stays_on_the_games_in_a_window_made_smaller() {
        use cordial_shell::network;
        adw::init().unwrap();
        let page = Page::new(&gtk::Label::new(None), Rc::default());
        // The page is made smaller inside the window, for the compositor may not give
        // a window its size.
        gtk::Window::builder().child(&page).default_width(1024).default_height(800).build().present();
        let resize = |width: i32| {
            page.set_margin_end(1024 - width);
            let started = std::time::Instant::now();
            // And some more: GTK moves a lost focus in the frame after.
            while page.width() != width || started.elapsed() < Duration::from_millis(300) {
                assert!(started.elapsed() < Duration::from_secs(10));
                glib::MainContext::default().iteration(false);
            }
            assert_eq!(page.imp().pocket.get(), width < 700);
        };
        // A profile whose check fails, so nothing is asked for.
        let dir = tempfile::tempdir().unwrap();
        let refuses = network::NetworkConfig { mode: network::Mode::VpnRequired, check: vec!["false".into()] };
        network::save(dir.path(), &refuses).unwrap();
        let games = &page.parts().played;
        games.show(&[Played { universe: 1, place: 10, ..Default::default() }], dir.path());
        resize(1000);
        assert!(games.focus_first());
        resize(480);
        assert!(played::has_focus_inside(games.row()));
        resize(1000);
        assert!(played::has_focus_inside(games));
        // Nor does Play lose it to them.
        page.parts().go.grab_focus();
        resize(480);
        assert!(page.parts().go.is_focus());
    }

    fn settle() {
        let started = std::time::Instant::now();
        while started.elapsed() < Duration::from_millis(300) {
            glib::MainContext::default().iteration(false);
        }
    }

    /// A page with one game played, in a window with room for every layout. Nothing
    /// is asked for the profile the game is from, whose check fails.
    fn shown(layout: LauncherLayout) -> (Page, Rc<RefCell<ShellConfig>>, gtk::Window, tempfile::TempDir) {
        use cordial_shell::network;
        let config = Rc::new(RefCell::new(ShellConfig::default()));
        config.borrow_mut().launcher_layout = layout;
        config.borrow_mut().logo_3d = false;
        let page = Page::new(&gtk::Label::new(None), config.clone());
        page.describe();
        let dir = tempfile::tempdir().unwrap();
        let refuses = network::NetworkConfig { mode: network::Mode::VpnRequired, check: vec!["false".into()] };
        network::save(dir.path(), &refuses).unwrap();
        page.parts().played.show(&[Played { universe: 1, place: 10, ..Default::default() }], dir.path());
        let window = gtk::Window::builder().default_width(1024).default_height(754).child(&page).build();
        window.present();
        settle();
        (page, config, window, dir)
    }

    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn the_header_bar_is_white_only_while_the_picture_is_under_it() {
        adw::init().unwrap();
        let (page, _, window, _dir) = shown(LauncherLayout::Backdrop);
        assert_eq!(page.imp().other.get(), Some(LauncherLayout::Backdrop));
        // As with a banner up: the page stays under the header bar's own colour.
        assert!(!window.has_css_class("over-picture"));
        page.set_top(46);
        settle();
        assert!(window.has_css_class("over-picture"));
        page.set_top(0);
        assert!(!window.has_css_class("over-picture"));
    }

    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn the_open_bar_does_not_leave_the_chosen_game_to_be_read() {
        // To read back what a screen reader is told.
        use libadwaita::glib::translate::ToGlibPtr;
        std::env::set_var("GTK_A11Y", "test");
        adw::init().unwrap();
        let (page, _, _window, _dir) = shown(LauncherLayout::Sidebar);
        let about = &page.parts().played.others().about;
        let told = || {
            (
                gtk::test_accessible_has_relation(&page.parts().go, gtk::AccessibleRelation::DescribedBy),
                // Whether it is true: GTK sets the state itself as well, to false.
                // SAFETY: a boolean state takes one gboolean, and the answer is null
                // where the value is that one.
                unsafe {
                    let about: *mut gtk::ffi::GtkAccessible = about.upcast_ref::<gtk::Accessible>().to_glib_none().0;
                    gtk::ffi::gtk_test_accessible_check_state(about, gtk::ffi::GTK_ACCESSIBLE_STATE_HIDDEN, 1).is_null()
                },
            )
        };
        assert_eq!(told(), (true, false));
        page.expand("");
        assert_eq!(told(), (false, true));
        page.collapse();
        assert_eq!(told(), (true, false));
    }

    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn a_layout_is_taken_up_when_settings_closes_and_not_at_a_resize_before() {
        adw::init().unwrap();
        let (page, config, _window, _dir) = shown(LauncherLayout::Shelf);
        config.borrow_mut().launcher_layout = LauncherLayout::PlayerCard;
        page.queue_resize();
        settle();
        assert_eq!(page.imp().other.get(), None);
        page.describe();
        settle();
        assert_eq!(page.imp().other.get(), Some(LauncherLayout::PlayerCard));
    }

    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn choosing_another_profile_cancels_the_search_and_drops_its_rows() {
        adw::init().unwrap();
        let config = Rc::new(RefCell::new(ShellConfig::default()));
        config.borrow_mut().profile = "one".into();
        let page = Page::new(&gtk::Label::new(None), config.clone());
        page.expand("a");
        let (asker, edit) = (page.asker().unwrap(), page.imp().edit.get());
        page.add_row(&page.parts().rows, &gtk::Box::default(), Some("10".into()), "A game".into());
        // Said again for the same profile, as when a build is installed.
        page.describe();
        assert!(!asker.cancelled() && page.imp().found.borrow().len() == 1);
        config.borrow_mut().profile = "two".into();
        page.describe();
        assert!(asker.cancelled() && page.imp().found.borrow().is_empty());
        assert!(page.imp().edit.get() > edit, "an answer for the old profile would still be shown");
    }

    #[test]
    fn a_refused_search_is_asked_once_more_and_only_for_what_is_still_typed() {
        let busy = Err(Failed::Busy(Duration::from_secs(5)));
        let run = |first: Result<Vec<Game>, Failed>, wanted| {
            let (asked, paused) = (Cell::new(0), Cell::new(Duration::ZERO));
            let ask = || {
                asked.set(asked.get() + 1);
                std::future::ready(first.clone())
            };
            let pause = |long| {
                paused.set(long);
                std::future::ready(())
            };
            let answer = glib::MainContext::new().block_on(patiently(ask, pause, || wanted));
            assert_eq!(answer, first);
            (asked.get(), paused.get().as_secs())
        };
        assert_eq!(run(busy.clone(), true), (2, 5));
        assert_eq!(run(busy, false), (1, 5));
        assert_eq!(run(Err(Failed::NoAnswer), true), (1, 0));
        assert_eq!(run(Ok(Vec::new()), true), (1, 0));
    }

    #[test]
    fn a_link_is_never_searched_for() {
        for link in [
            "https://www.roblox.com/share?code=abc&type=Server",
            "roblox.com/games/920587237/x?privateServerLinkCode=a b",
            "join me: https://www.roblox.com/games/1818/x?privateServerLinkCode=1",
            "920587237/x?privateServerLinkCode=1",
            "ro.blox.com/Ebh5?pid=share",
            "share?code=abc&type=Server",
            "roblox-player:1+launchmode:play+gameinfo:secret and more",
            "31415926535897932384626433832795",
            "99999999999999999999",
            "code: 31415926535897932384626433832795",
            "3f2a9c0de4b85147a6d0c9e8f7b61a25",
            "3f2a9c0d-e4b8-5147-a6d0-c9e8f7b61a25",
            "discord.gg/x",
            "join discord.gg/x now",
        ] {
            assert!(is_link(link), "{link}");
        }
        for name in [
            "phantom forces",
            "Adopt Me!",
            "[UPD] Tower: Defence",
            "ドア",
            "Natural Disaster Survival 2",
            "99 Nights in the Forest",
            "1v1.LOL",
            "[UPD 24.5] 1/2 Tycoon",
            "supercalifragilisticexpialidocious",
        ] {
            assert!(!is_link(name), "{name}");
        }
    }

    #[test]
    fn a_private_server_code_is_never_shown() {
        let shown = |text: &str| describe_join(text, &deep_link::from_pasted(text).unwrap());
        assert_eq!(
            shown("https://www.roblox.com/games/920587237/x?privateServerLinkCode=12345"),
            ("Place 920587237".into(), "Private server, from your link")
        );
        assert_eq!(shown("roblox.com/games/1818"), ("Place 1818".into(), "From your link"));
        assert_eq!(shown("1818"), ("Place 1818".into(), "From its ID"));
    }
}
