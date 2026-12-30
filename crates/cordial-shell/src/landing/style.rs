//! The launcher page's CSS, its artwork and its glyphs.

use std::time::Duration;
use cordial_shell::branding::self;
use cordial_shell::character;
use libadwaita::gtk;
use libadwaita::gtk::{cairo, gdk, glib, graphene, gsk};
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;
use crate::shell_config::LauncherLayout;
use super::layout::Rect;

/// Points rather than pixels, so the desktop's text scaling reaches them,
/// except the name, which is readable anyway and at twice the size ran over the
/// logo. A small window's smaller name is set by [`Layout`], not by a class of
/// its own, which would be another size to measure.
///
/// Only Adwaita's colour names, so light, dark and accent need no second sheet.
/// The focus ring is inside the button in the label's colour, because Adwaita's
/// half-accent ring vanishes on an accent button.
pub(super) const CSS: &str = "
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
pub(super) const CLASSES: [(LauncherLayout, &str); 3] = [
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

/// The application icon's artwork, from the numbers in its SVG. Drawn, because
/// an icon looked up by name is missing when Cordial runs from a build
/// directory.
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
pub(super) const REDRAW: Duration = Duration::from_millis(150);

/// Whether a logo drawn at one size can stand in for one at the other. A window
/// being maximised is a larger step, and would be blurred.
pub(super) fn is_near(drawn: i32, pixels: i32) -> bool {
    drawn.abs_diff(pixels) * 20 <= pixels.unsigned_abs()
}

pub(super) fn logo_texture(pixels: i32) -> Result<gdk::Texture, Box<dyn std::error::Error>> {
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
pub(super) const BLURRED: (f32, f32) = (480.0, 270.0);

/// `picture` blurred and darkened, once, or every frame of the character in front of it
/// would do it again.
pub(super) fn blurred(picture: &gdk::Texture, renderer: &gsk::Renderer) -> Option<gdk::Texture> {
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
