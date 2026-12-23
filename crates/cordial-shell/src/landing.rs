//! The launcher's page: a cropped logo, what is installed, Play and Join.
//!
//! **Join is one widget that changes size.** The pill grows into the text field
//! and Play slides to its right end, so nothing is swapped in the middle of the
//! motion. That needs every child placed from one number, which is what [`Page`]
//! is for: [`Layout::at`] is the whole of the geometry and has no GTK in it.
//!
//! Both buttons only activate `win.launch` and `win.join`. What those mean, and
//! refusing when they cannot be done, stays in `window.rs`.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use cordial_shell::branding::{self, Brand};
use cordial_shell::{profile, version};
use cordial_update::store;
use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::gtk::{cairo, gdk, gio, glib, graphene, gsk, pango};
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use crate::deep_link::{self, Pasted};
use crate::shell_config::ShellConfig;

/// How long the bar takes to open. The CSS below repeats it for the corners.
const MOTION_MS: u32 = 300;

/// Points rather than pixels, so the desktop's text scaling reaches them. The
/// name is the exception: it can be read at any setting, and at twice the size
/// it was cut short or ran over the logo in a narrow window.
/// `window_fg_color` and `window_bg_color` swap in light mode, which is what
/// turns the white Play button into a dark one without a second sheet.
const CSS: &str = "
.landing-title { font-size: 64px; font-weight: 800; letter-spacing: -2px; color: @accent_bg_color; }
.landing-art { color: @window_bg_color; }
.landing-version { font-size: 11.25pt; opacity: .85; }
.landing-roblox { font-size: 9.75pt; opacity: .72; }
.landing-text { transition: opacity 140ms; }
.landing.open .landing-text { opacity: 0; transition: opacity 50ms; }
.landing-field { background: alpha(@window_fg_color, .1); border-radius: 23px;
    transition: border-radius 300ms cubic-bezier(.2,.85,.25,1), background 300ms; }
.landing.open .landing-field { background: alpha(@window_fg_color, .06); border-radius: 17px;
    box-shadow: inset 0 0 0 1px alpha(@window_fg_color, .12); }
.landing button { font-size: 11.25pt; }
button.landing-join { background: none; border-radius: 23px; padding: 0 23px; font-weight: 600;
    transition: opacity 100ms; }
button.landing-join:hover { background: alpha(@window_fg_color, .06); }
.landing.open button.landing-join { opacity: 0; }
.landing-find, .landing-entry { opacity: 0; transition: opacity 160ms 90ms; }
.landing.open .landing-find, .landing.open .landing-entry { opacity: 1; }
.landing-entry { font-size: 13.5pt; }
.landing-entry > placeholder { opacity: .72; }
button.landing-go { background: @window_fg_color; color: @window_bg_color; border-radius: 23px;
    padding: 0 18px; font-weight: 700;
    transition: border-radius 300ms cubic-bezier(.2,.85,.25,1), opacity 150ms; }
button.landing-go:hover { opacity: .9; }
.landing.open button.landing-go { border-radius: 11px; }
.landing-result { opacity: 0; transition: opacity 120ms; }
.landing.open .landing-result { opacity: 1; transition: opacity 180ms 130ms; }
.landing-result button { padding: 9px 14px 9px 10px; border-radius: 12px; font-weight: 500; }
.landing-place { min-width: 44px; min-height: 44px; border-radius: 9px; background: alpha(@window_fg_color, .08); }
.landing-dim { font-size: 9.75pt; font-weight: 400; opacity: .72; }
";

const BUTTON_HEIGHT: f64 = 46.0;
const FIELD_HEIGHT: f64 = 62.0;

/// `x, y, width, height` in the page's own coordinates.
type Rect = (f64, f64, f64, f64);

/// Where everything is, for a page this size with the bar `t` of the way open.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Layout {
    art: Rect,
    /// The text's bottom left corner; it grows upwards from here.
    text: (f64, f64),
    field: Rect,
    go: Rect,
    result: Rect,
}

impl Layout {
    /// Drawn for 1024x754 under the header bar. `go` and `join` are the widths
    /// the two buttons want, which a long translation or large text raises.
    fn at(w: f64, h: f64, t: f64, go: f64, join: f64) -> Layout {
        let mix = |closed: f64, open: f64| closed + (open - closed) * t;
        let side = if w < 600.0 { 24.0 } else { 64.0 };
        let foot = if h < 480.0 { 24.0 } else { 64.0 };
        let buttons = h - foot - BUTTON_HEIGHT;
        let (go_closed, go_open) = (go.max(130.0), go.max(108.0));
        let join_x = side + go_closed + 12.0;
        let join = join.max(112.0);

        let bar_y = (h * 0.138).round().clamp(16.0, 104.0);
        let bar_w = (w - 2.0 * side).min(580.0);

        // The logo scales with the window and is cropped by its right edge. It
        // never comes further left than the controls: a small window shows less
        // of it instead of putting text on top of it.
        let scale = (w / 1024.0).min(h / 754.0).clamp(0.7, 1.6);
        let art_closed = (w - 634.0 * scale).max(join_x + join - 18.0);
        let art_open = (art_closed + 290.0 * scale).max(side + bar_w + 36.0);

        let round = |r: Rect| (r.0.round(), r.1.round(), r.2.round(), r.3.round());
        // Whole pixels throughout: text drawn between two of them left rows of
        // itself behind on the background as it slid.
        Layout {
            art: round((mix(art_closed, art_open), 16.0 * scale, 1080.0 * scale, 1080.0 * scale)),
            text: (side, (buttons - 33.0 - 120.0 * t).round()),
            field: round((mix(join_x, side), mix(buttons, bar_y), mix(join, bar_w), mix(BUTTON_HEIGHT, FIELD_HEIGHT))),
            go: round((
                mix(side, side + bar_w - go_open - 8.0),
                mix(buttons, bar_y + 8.0),
                mix(go_closed, go_open),
                BUTTON_HEIGHT,
            )),
            result: (side, bar_y + FIELD_HEIGHT + 12.0, bar_w, (h - bar_y - FIELD_HEIGHT - 24.0).max(0.0)),
        }
    }
}

/// `colour` as OKLab lightness, a and b.
fn to_oklab(c: [f64; 3]) -> [f64; 3] {
    let [r, g, b] = c.map(linear);
    let l = (0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt();
    let m = (0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt();
    let s = (0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt();
    [
        0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
    ]
}

/// Back to sRGB, with a channel the screen cannot show cut off at its limit.
fn from_oklab([l, a, b]: [f64; 3]) -> [f64; 3] {
    let x = (l + 0.3963377774 * a + 0.2158037573 * b).powi(3);
    let y = (l - 0.1055613458 * a - 0.0638541728 * b).powi(3);
    let z = (l - 0.0894841775 * a - 1.2914855480 * b).powi(3);
    [
        4.0767416621 * x - 3.3077115913 * y + 0.2309699292 * z,
        -1.2684380046 * x + 2.6097574011 * y - 0.3413193965 * z,
        -0.0041960863 * x - 0.7034186147 * y + 1.7076147010 * z,
    ]
    .map(|v| if v <= 0.0031308 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }.clamp(0.0, 1.0))
}

fn linear(v: f64) -> f64 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

/// WCAG 2 contrast ratio, 1 to 21.
fn contrast(a: [f64; 3], b: [f64; 3]) -> f64 {
    let luminance = |c: [f64; 3]| {
        let [r, g, b] = c.map(linear);
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The accent, moved away from the background only until it can be read on it.
///
/// Adwaita's own `@accent_color` is made for this and goes much further: it
/// turns every accent into a pastel, which at this size is no longer the colour
/// somebody chose. 4.5:1 is WCAG's figure for body text.
fn readable(accent: [f64; 3], background: [f64; 3]) -> [f64; 3] {
    const ENOUGH: f64 = 4.5;
    let [l, a, b] = to_oklab(accent);
    let lighter = to_oklab(background)[0] < 0.5;
    let mut tried = accent;
    for step in 0..=100 {
        if contrast(tried, background) >= ENOUGH {
            return tried;
        }
        let by = f64::from(step) / 100.0;
        tried = from_oklab([if lighter { (l + by).min(1.0) } else { (l - by).max(0.0) }, a, b]);
    }
    if lighter {
        [1.0; 3]
    } else {
        [0.0; 3]
    }
}

fn channels(c: gdk::RGBA) -> [f64; 3] {
    [c.red(), c.green(), c.blue()].map(f64::from)
}

/// The application icon's artwork, from the numbers in its SVG.
///
/// Drawn rather than loaded: an icon looked up by name is a full page of
/// "missing image" when Cordial runs from a build directory, and this is a few
/// fills. It also stays sharp at any window size and scale.
fn draw_art(cr: &cairo::Context, size: f64) -> Result<(), cairo::Error> {
    let stops = match branding::current() {
        Brand::Cordial => [(1.0, 0.106, 0.42), (1.0, 0.478, 0.094), (0.706, 0.902, 0.0)],
        Brand::Frostbite => [(0.0, 0.894, 0.58), (0.0, 0.522, 0.906), (0.294, 0.098, 1.0)],
    };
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
        cr.rotate(if on { 13f64 } else { -13f64 }.to_radians());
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
    for (at, (r, g, b)) in [0.0, 0.45, 1.0].into_iter().zip(stops) {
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

fn logo_texture(pixels: i32) -> Result<gdk::Texture, Box<dyn std::error::Error>> {
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, pixels, pixels)?;
    draw_art(&cairo::Context::new(&surface)?, f64::from(pixels))?;
    let stride = surface.stride() as usize;
    let bytes = glib::Bytes::from(&*surface.data()?);
    // Cairo's ARGB32 is a native-endian word, which this names on both x86-64
    // and ARM64.
    Ok(gdk::MemoryTexture::new(pixels, pixels, gdk::MemoryFormat::B8g8r8a8Premultiplied, &bytes, stride).upcast())
}

/// The launcher's own icons, on a 16 pixel grid: the page's and the header bar's.
///
/// Not themed ones: Breeze and Adwaita draw the same names so differently that
/// the page would be a different design on each desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyph {
    Play,
    Link,
    Find,
    Menu,
    /// The Roblox build.
    Build,
    /// The Roblox build, with a newer one waiting.
    NewBuild,
}

pub fn glyph(which: Glyph) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::builder()
        .content_width(16)
        .content_height(16)
        .valign(gtk::Align::Center)
        .accessible_role(gtk::AccessibleRole::Presentation)
        .build();
    area.set_draw_func(move |area, cr, _, _| {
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
            Glyph::Menu => {
                cr.set_line_width(2.0);
                for y in [4.0, 8.0, 12.0] {
                    cr.move_to(2.5, y);
                    cr.line_to(13.5, y);
                }
            }
            Glyph::Build | Glyph::NewBuild => {
                cr.move_to(8.0, 2.5);
                cr.line_to(8.0, 10.0);
                cr.move_to(5.0, 7.0);
                cr.line_to(8.0, 10.0);
                cr.line_to(11.0, 7.0);
                cr.move_to(3.0, 13.0);
                cr.line_to(13.0, 13.0);
                if which == Glyph::NewBuild {
                    let _ = cr.stroke();
                    cr.arc(13.0, 3.0, 2.5, 0.0, std::f64::consts::TAU);
                    let _ = cr.fill();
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

struct Parts {
    art: adw::Bin,
    text: gtk::Box,
    title: gtk::Label,
    roblox: gtk::Label,
    field: gtk::Overlay,
    join: gtk::Button,
    entry: gtk::Text,
    go: gtk::Button,
    go_label: gtk::Label,
    result: gtk::Box,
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
        /// The logo, and how many pixels across it was drawn.
        pub(super) logo: RefCell<Option<(i32, gdk::Texture)>>,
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
        fn logo(&self, size: f64) -> Option<gdk::Texture> {
            let scale = self.obj().native().and_then(|n| n.surface()).map_or(1.0, |s| s.scale());
            let pixels = (size * scale).ceil() as i32;
            if let Some((_, texture)) = self.logo.borrow().as_ref().filter(|(drawn, _)| *drawn == pixels) {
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
            Some(texture)
        }
    }

    impl WidgetImpl for Page {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            if let Some(at) = self.parts.get().and_then(|p| p.art.compute_bounds(&*self.obj())) {
                if let Some(logo) = self.logo(f64::from(at.width())) {
                    snapshot.append_texture(&logo, &at);
                }
            }
            self.parent_snapshot(snapshot);
        }

        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let text = self.parts.get().map_or(0, |p| p.text.measure(orientation, -1).0);
            // The sides and foot of the smallest layout, and the buttons.
            let (least, wanted) = match orientation {
                gtk::Orientation::Horizontal => {
                    let wants = |w: &gtk::Button, least: i32| w.measure(orientation, -1).1.max(least);
                    let buttons = self.parts.get().map_or(0, |p| wants(&p.go, 130) + 12 + wants(&p.join, 112));
                    (text.max(buttons) + 48, 1024)
                }
                _ => (text + 33 + BUTTON_HEIGHT as i32 + 24 + 12, 754),
            };
            (least, wanted.max(least), -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let Some(p) = self.parts.get() else { return };
            let wants = |w: &gtk::Widget| f64::from(w.measure(gtk::Orientation::Horizontal, -1).1);
            let at = Layout::at(
                f64::from(width),
                f64::from(height),
                self.t.get(),
                wants(p.go.upcast_ref()),
                wants(p.join.upcast_ref()),
            );
            // Mirrored here for right to left. GTK mirrors margins and labels
            // but not an allocation of one's own, so Play covered the text.
            let rtl = self.obj().direction() == gtk::TextDirection::Rtl;
            let put = |child: &gtk::Widget, (x, y, w, h): Rect| {
                let (least_w, ..) = child.measure(gtk::Orientation::Horizontal, -1);
                let w = (w as i32).max(least_w);
                let (least_h, ..) = child.measure(gtk::Orientation::Vertical, w);
                let x = if rtl { f64::from(width - w) - x } else { x };
                let to = gsk::Transform::new().translate(&graphene::Point::new(x as f32, y as f32));
                child.allocate(w, (h as i32).max(least_h), -1, Some(to));
            };
            put(p.art.upcast_ref(), at.art);
            let text_w = wants(p.text.upcast_ref()).min(f64::from(width) - 2.0 * at.text.0);
            let text_h = f64::from(p.text.measure(gtk::Orientation::Vertical, text_w as i32).1);
            put(p.text.upcast_ref(), (at.text.0, at.text.1 - text_h, text_w, text_h));
            put(p.field.upcast_ref(), at.field);
            put(p.go.upcast_ref(), at.go);
            put(p.result.upcast_ref(), at.result);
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
    pub fn new(note: &gtk::Label) -> Page {
        let page: Page = glib::Object::new();
        page.add_css_class("landing");
        page.set_overflow(gtk::Overflow::Hidden);

        let css = gtk::CssProvider::new();
        css.load_from_string(CSS);
        gtk::style_context_add_provider_for_display(
            &WidgetExt::display(&page),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );

        // Empty: it holds the logo's place and the window's colour, and the page
        // draws the logo there itself.
        let art = adw::Bin::builder()
            .can_target(false)
            .css_classes(["landing-art"])
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();

        let label = |text: &str, class: &str| {
            gtk::Label::builder()
                .label(text)
                .xalign(0.0)
                .ellipsize(pango::EllipsizeMode::End)
                .css_classes([class])
                .build()
        };
        let title = label(branding::current().name(), "landing-title");
        let channel = label(&format!("{} {}", version::channel().name(), version::VERSION), "landing-version");
        let roblox = label("", "landing-roblox");
        let text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .can_target(false)
            .css_classes(["landing-text"])
            .build();
        text.append(&title);
        text.append(&channel);
        text.append(&roblox);
        note.set_xalign(0.0);
        note.set_justify(gtk::Justification::Left);
        note.set_max_width_chars(40);
        text.append(note);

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
        let go = gtk::Button::builder().child(&content(Glyph::Play, &go_label)).css_classes(["landing-go"]).build();

        let find = glyph(Glyph::Find);
        find.add_css_class("landing-find");
        find.set_halign(gtk::Align::Start);
        find.set_margin_start(23);
        find.set_can_target(false);
        let entry = gtk::Text::builder()
            .placeholder_text("Paste a link or place ID")
            .can_focus(false)
            .can_target(false)
            .margin_start(54)
            .margin_end(130)
            .css_classes(["landing-entry"])
            .build();
        entry.update_property(&[gtk::accessible::Property::Label("Link or place ID")]);
        // The bar starts closed, and `set_open` only speaks up on a change.
        entry.update_state(&[gtk::accessible::State::Hidden(true)]);
        let field = gtk::Overlay::builder()
            .child(&gtk::Box::new(gtk::Orientation::Horizontal, 0))
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["landing-field"])
            .build();
        field.add_overlay(&find);
        field.add_overlay(&entry);
        field.add_overlay(&join);

        let result = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .can_target(false)
            .css_classes(["landing-result"])
            .build();

        // In this order, so Play is drawn over the field it slides into.
        for child in [art.upcast_ref::<gtk::Widget>(), text.upcast_ref(), result.upcast_ref(), field.upcast_ref()] {
            child.set_parent(&page);
        }
        go.set_parent(&page);

        let weak = page.downgrade();
        join.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.expand("");
            }
        });
        let weak = page.downgrade();
        go.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.go();
            }
        });
        let weak = page.downgrade();
        entry.connect_changed(move |_| {
            if let Some(page) = weak.upgrade() {
                page.typed();
            }
        });
        // Not the window's default widget: Settings is a dialog inside the same
        // window, and Return on a row there started Roblox behind it.
        let weak = page.downgrade();
        entry.connect_activate(move |_| {
            if let Some(page) = weak.upgrade() {
                page.go();
            }
        });

        let weak = page.downgrade();
        let target = adw::CallbackAnimationTarget::new(move |t| {
            if let Some(page) = weak.upgrade() {
                page.imp().t.set(t);
                page.queue_allocate();
            }
        });
        let motion = adw::TimedAnimation::new(&page, 0.0, 1.0, MOTION_MS, target);
        motion.set_easing(adw::Easing::EaseOutQuart);
        let _ = page.imp().motion.set(motion);
        let _ = page.imp().parts.set(Parts { art, text, title, roblox, field, join, entry, go, go_label, result });

        // The accent and light or dark can both change while this is open.
        page.connect_map(|page| page.colour_title());
        let weak = page.downgrade();
        adw::StyleManager::default().connect_notify_local(None, move |_, _| {
            let weak = weak.clone();
            // After the new sheet has been applied, since it is read back.
            glib::idle_add_local_once(move || {
                if let Some(page) = weak.upgrade() {
                    page.colour_title();
                }
            });
        });
        page
    }

    fn parts(&self) -> &Parts {
        self.imp().parts.get().expect("set before new() returns")
    }

    /// What the focus starts on.
    pub fn first_focus(&self) -> &gtk::Button {
        &self.parts().go
    }

    fn colour_title(&self) {
        let p = self.parts();
        let [r, g, b] = readable(channels(WidgetExt::color(&p.title)), channels(WidgetExt::color(&p.art)))
            .map(|v| (v * 65535.0) as u16);
        let attributes = pango::AttrList::new();
        attributes.insert(pango::AttrColor::new_foreground(r, g, b));
        p.title.set_attributes(Some(&attributes));
    }

    /// Say which Roblox Play starts, now and whenever the store changes.
    pub fn describe(&self, config: &Rc<RefCell<ShellConfig>>) {
        let config = config.borrow();
        self.parts().roblox.set_text(&roblox_line(&config));
    }

    /// Re-describe when a build is installed or removed, whichever of the
    /// updater, Settings or another Cordial did it.
    pub fn watch_builds(&self, config: &Rc<RefCell<ShellConfig>>) {
        let root = gio::File::for_path(store::root());
        let monitor = match root.monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) {
            Ok(monitor) => monitor,
            Err(e) => return tracing::debug!(target: "window", "not watching the Roblox builds: {e}"),
        };
        let weak = self.downgrade();
        let config = config.clone();
        monitor.connect_changed(move |_, _, _, _| {
            if let Some(page) = weak.upgrade() {
                page.describe(&config);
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

    /// Play, or join what is in the bar. An empty bar is not a refusal: Return
    /// there means the same as Return with the bar closed.
    fn go(&self) {
        let text = self.parts().entry.text().to_string();
        if text.trim().is_empty() {
            let _ = self.activate_action("win.launch", None);
            return;
        }
        // Closed only when the join was accepted, so a refused paste can be
        // corrected in place rather than retyped.
        let accepted = deep_link::from_pasted(&text).is_ok();
        let _ = self.activate_action("win.join", Some(&text.to_variant()));
        if accepted {
            self.collapse();
        }
    }

    fn typed(&self) {
        let p = self.parts();
        let text = p.entry.text();
        let text = text.trim();
        p.go_label.set_text(if text.is_empty() { "Play" } else { "Join" });
        while let Some(old) = p.result.first_child() {
            p.result.remove(&old);
        }
        if text.is_empty() {
            return;
        }
        match deep_link::from_pasted(text) {
            Ok(pasted) => p.result.append(&self.result_row(text, &pasted)),
            Err(_) => {
                let note = gtk::Label::builder()
                    .label("Not a Roblox game link or a place ID")
                    .xalign(0.0)
                    .wrap(true)
                    .margin_start(10)
                    .margin_top(12)
                    .css_classes(["landing-dim"])
                    .build();
                p.result.append(&note);
            }
        }
    }

    fn result_row(&self, text: &str, pasted: &Pasted) -> gtk::Button {
        let (name, about) = describe_join(text, pasted);
        let icon = gtk::CenterBox::builder().valign(gtk::Align::Center).css_classes(["landing-place"]).build();
        icon.set_center_widget(Some(&glyph(Glyph::Link)));
        let name = gtk::Label::builder().label(name).xalign(0.0).build();
        let about = gtk::Label::builder().label(about).xalign(0.0).css_classes(["landing-dim"]).build();
        let lines = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).build();
        lines.append(&name);
        lines.append(&about);
        let content = gtk::Box::builder().spacing(15).build();
        content.append(&icon);
        content.append(&lines);
        let row = gtk::Button::builder().child(&content).css_classes(["flat"]).build();
        let weak = self.downgrade();
        row.connect_clicked(move |_| {
            if let Some(page) = weak.upgrade() {
                page.go();
            }
        });
        row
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

/// `2.749.0.1427` as `2.749`, which is what people call it.
fn with_date(version: &str, date: Option<&str>) -> String {
    let short = version.split('.').take(2).collect::<Vec<_>>().join(".");
    match date {
        Some(date) => format!("Roblox {short}  ·  updated {date}"),
        None => format!("Roblox {short}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(c: u32) -> [f64; 3] {
        [c >> 16, c >> 8 & 0xff, c & 0xff].map(|v| f64::from(v) / 255.0)
    }

    /// GNOME's nine accents, on Adwaita's dark and light windows.
    #[test]
    fn every_accent_can_be_read_in_dark_and_in_light() {
        let accents =
            [0x9141ac, 0x3584e4, 0x2190a4, 0x3a944a, 0xc88800, 0xed5b00, 0xe62d42, 0xd56199, 0x6f8396].map(hex);
        for background in [0x222226, 0xfafafb].map(hex) {
            for accent in accents {
                let title = readable(accent, background);
                assert!(contrast(title, background) >= 4.5, "{accent:?} on {background:?}");
                assert!(
                    contrast(title, background) < 5.0 || title == accent,
                    "{accent:?} moved further than it had to"
                );
            }
        }
    }

    #[test]
    fn an_accent_that_already_reads_is_left_alone() {
        assert_eq!(readable(hex(0xffffff), hex(0x222226)), hex(0xffffff));
        assert_eq!(readable(hex(0x222226), hex(0xfafafb)), hex(0x222226));
    }

    /// The prototype's numbers, which are for a 46 pixel header bar.
    #[test]
    fn the_designed_size_is_the_design() {
        let closed = Layout::at(1024.0, 754.0, 0.0, 0.0, 0.0);
        assert_eq!(closed.go, (64.0, 644.0, 130.0, 46.0));
        assert_eq!(closed.field, (206.0, 644.0, 112.0, 46.0));
        assert_eq!(closed.art, (390.0, 16.0, 1080.0, 1080.0));
        let open = Layout::at(1024.0, 754.0, 1.0, 0.0, 0.0);
        assert_eq!(open.field, (64.0, 104.0, 580.0, 62.0));
        assert_eq!(open.go, (528.0, 112.0, 108.0, 46.0));
        assert_eq!(open.art.0, 680.0);
    }

    #[test]
    fn nothing_overlaps_or_leaves_the_page_at_any_size() {
        for w in (320..2600).step_by(40) {
            for h in (300..1500).step_by(50) {
                let (w, h) = (f64::from(w), f64::from(h));
                let shut = Layout::at(w, h, 0.0, 0.0, 0.0);
                assert!(shut.go.0 + shut.go.2 < shut.field.0, "{w}x{h}");
                assert!(shut.field.0 + shut.field.2 <= w, "{w}x{h}");
                // The logo's own shape starts a little inside its square.
                assert!(shut.art.0 + 0.06 * shut.art.2 >= shut.field.0 + shut.field.2, "{w}x{h}");
                let open = Layout::at(w, h, 1.0, 0.0, 0.0);
                assert!(open.field.0 + open.field.2 <= w, "{w}x{h}");
                assert!(open.go.0 >= open.field.0 && open.go.0 + open.go.2 <= open.field.0 + open.field.2);
                assert!(open.art.0 >= open.field.0 + open.field.2, "{w}x{h}");
            }
        }
    }

    #[test]
    fn the_roblox_line_is_short_and_dated_only_when_that_is_known() {
        assert_eq!(with_date("2.749.0.1427", Some("16 Dec 2026")), "Roblox 2.749  ·  updated 16 Dec 2026");
        assert_eq!(with_date("2.749.0.1427", None), "Roblox 2.749");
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
