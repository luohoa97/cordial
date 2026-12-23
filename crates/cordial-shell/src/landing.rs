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
use crate::played::{self, Slideshow};
use crate::shell_config::ShellConfig;
use crate::sleigh::{self, Sleigh};

/// How long the bar takes to open. The CSS below repeats it for the corners.
const MOTION_MS: u32 = 300;

/// The most played games above what the search finds.
const MOST_PLAYED: usize = 3;

/// How long the typing has to pause before the search is asked. Roblox takes four
/// searches a second and refuses the rest, and 200 ms was five.
const PAUSE: Duration = Duration::from_millis(300);

/// Points rather than pixels, so the desktop's text scaling reaches them. The
/// name is the exception: it can be read at any setting, and at twice the size
/// it was cut short or ran over the logo in a narrow window.
/// `window_fg_color` and `window_bg_color` swap in light mode, which is what
/// turns the open bar round without a second sheet. The `landing_` colours come
/// from [`Colours::css`], which is loaded again whenever the paint changes.
///
/// The focus ring is inside the button and in its label's colour. Adwaita's is
/// half the accent, which vanishes on a button that is the accent, and outside
/// the button no one colour shows on both the paint and the window.
const CSS: &str = "
.landing-paint { color: @accent_bg_color; transition: opacity 140ms; }
.landing-title { font-size: 64px; font-weight: 800; letter-spacing: -2px; color: @landing_title; }
.landing-version { font-size: 11.25pt; }
.landing-roblox { font-size: 9.75pt; }
.landing-text { color: @landing_text; transition: opacity 140ms; }
.landing-text > label { opacity: 1; }
.landing.open .landing-text { opacity: 0; transition: opacity 50ms; }
.landing.open .landing-paint { opacity: 0; }
.landing-field { background: @landing_join; border-radius: 23px;
    transition: border-radius 300ms cubic-bezier(.2,.85,.25,1), background 300ms; }
.landing.open .landing-field { background: alpha(@window_fg_color, .06); border-radius: 17px;
    box-shadow: inset 0 0 0 1px alpha(@window_fg_color, .12); }
.landing button { font-size: 11.25pt; }
button.landing-go:focus-visible, button.landing-join:focus-visible { outline: 2px solid currentColor; outline-offset: -5px; }
button.landing-join { background: none; color: @landing_join_text; border-radius: 23px; padding: 0 23px; font-weight: 600;
    transition: opacity 100ms; }
button.landing-join:hover { background: alpha(@window_fg_color, .06); }
.landing.open button.landing-join { opacity: 0; }
.landing-find, .landing-entry { opacity: 0; transition: opacity 160ms 90ms; }
.landing.open .landing-find, .landing.open .landing-entry { opacity: 1; }
.landing-entry { font-size: 13.5pt; }
.landing-entry > placeholder { opacity: .72; }
button.landing-go { background: @landing_play; color: @landing_play_text; border-radius: 23px;
    padding: 0 18px; font-weight: 700; box-shadow: 0 3px 8px alpha(black, .28);
    transition: border-radius 300ms cubic-bezier(.2,.85,.25,1), opacity 150ms; }
button.landing-go:hover { filter: brightness(1.1); }
.landing.open button.landing-go { border-radius: 11px; box-shadow: none; }
.landing-result { opacity: 0; transition: opacity 120ms; }
.landing.open .landing-result { opacity: 1; transition: opacity 180ms 130ms; }
/* A pointer that moves selects the row, so a hovered one must not look selected too. */
.landing-result button { background: none; padding: 9px 14px 9px 10px; border-radius: 12px; font-weight: 500; }
.landing-result button.selected { background: alpha(@window_fg_color, .08); }
.landing-rows { transition: opacity 120ms; }
.landing-rows.waiting { opacity: .45; }
button.landing-go.idle { opacity: .5; }
.landing-place { min-width: 44px; min-height: 44px; border-radius: 9px; background: alpha(@window_fg_color, .08); }
.landing-dim { font-size: 9.75pt; font-weight: 400; opacity: .72; }
.landing-more { margin-top: 8px; }
.landing-more title { margin-left: 10px; font-size: 9pt; opacity: .6; }
.landing-more title:hover { opacity: 1; }
.landing-more title > expander { margin-right: 6px; }
/* Dimmed, but the reason has to be readable. */
.landing-more button:disabled { filter: none; opacity: .7; }
";

/// Between the games played before and whatever is next to them.
const AROUND: f64 = 24.0;

const BUTTON_HEIGHT: f64 = 46.0;
const FIELD_HEIGHT: f64 = 62.0;

/// `x, y, width, height` in the page's own coordinates.
type Rect = (f64, f64, f64, f64);

type Rgb = [f64; 3];

/// What the page wears this month.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Look {
    /// Flat paint in the system's accent.
    Accent,
    /// Flat paint in the greens it was designed in.
    Green,
    /// The glossy dark green.
    Glossy,
}

impl Look {
    fn of(month: u32) -> Look {
        match month % 4 {
            0 => Look::Glossy,
            2 => Look::Green,
            _ => Look::Accent,
        }
    }

    fn art(self, dark: bool) -> &'static Art {
        match self {
            Look::Glossy => &GLOSSY,
            _ if dark => &LUMP,
            _ => &FLAT,
        }
    }
}

/// A picture of paint, at twice the size it has behind [`Art::TEXT`].
///
/// `FLAT` and `LUMP` are grey and take their colour from [`Colours::paint`].
struct Art {
    png: &'static [u8],
    size: (f64, f64),
    /// From the left of the text to the right of the paint. The picture goes on
    /// a little further, with the shadow.
    right: f64,
}

static FLAT: Art = Art { png: include_bytes!("landing/flat.png"), size: (358.5, 283.5), right: 266.0 };
static LUMP: Art = Art { png: include_bytes!("landing/lump.png"), size: (412.0, 243.5), right: 319.0 };
static GLOSSY: Art = Art { png: include_bytes!("landing/glossy.png"), size: (378.5, 291.5), right: 278.5 };

impl Art {
    /// The picture's top left corner, from the left of the text and the top of
    /// the buttons.
    const CORNER: (f64, f64) = (-72.0, -236.0);
    /// The block of text all three were drawn round.
    const TEXT: (f64, f64) = (208.0, 122.0);
    /// How much more one way than the other the paint may be pulled before it
    /// looks it. Past this it grows both ways.
    const STRETCH: f64 = 1.25;
    /// The grey that stands for the paint's own colour: lit edges are lighter.
    const GREY: f64 = 208.0 / 255.0;

    /// How much wider and taller the paint has to be for `text`. Never smaller
    /// than it was drawn: it is paint with a name on it, not a label's frame.
    fn growth(text: (f64, f64)) -> (f64, f64) {
        let (x, y) = ((text.0 / Self::TEXT.0).max(1.0), (text.1 / Self::TEXT.1).max(1.0));
        (x.max(y / Self::STRETCH), y.max(x / Self::STRETCH))
    }

    fn painted(&self, paint: Option<Rgb>) -> Option<gdk::Paintable> {
        let texture = gdk::Texture::from_bytes(&glib::Bytes::from_static(self.png))
            .inspect_err(|e| tracing::debug!(target: "window", "could not read the paint: {e}"))
            .ok()?;
        let snapshot = gtk::Snapshot::new();
        if let Some([r, g, b]) = paint.map(|c| c.map(|v| (v / Self::GREY) as f32)) {
            #[rustfmt::skip]
            let tint = graphene::Matrix::from_float([
                r, 0.0, 0.0, 0.0,
                0.0, g, 0.0, 0.0,
                0.0, 0.0, b, 0.0,
                0.0, 0.0, 0.0, 1.0,
            ]);
            snapshot.push_color_matrix(&tint, &graphene::Vec4::zero());
        }
        snapshot.append_texture(&texture, &graphene::Rect::new(0.0, 0.0, self.size.0 as f32, self.size.1 as f32));
        if paint.is_some() {
            snapshot.pop();
        }
        snapshot.to_paintable(None)
    }
}

/// The colours that belong to one paint.
struct Colours {
    /// None where the picture brings its own.
    paint: Option<Rgb>,
    title: Rgb,
    text: Rgb,
    play: Rgb,
    play_text: Rgb,
    /// Join and its label, or None for the window's own grey.
    join: Option<(Rgb, Rgb)>,
}

impl Colours {
    fn of(look: Look, dark: bool, accent: Rgb) -> Colours {
        match look {
            Look::Accent => {
                // Always dark lettering, as on the greens. White would need every
                // GNOME accent but purple darker than it is; this needs only
                // purple and red noticeably lighter.
                let ink = tone(accent, 0.2, 0.05);
                let paint = readable(accent, ink);
                Colours {
                    paint: Some(paint),
                    title: ink,
                    text: ink,
                    // Off the paint in the dark, and half on it in the light.
                    play: if dark { paint } else { tone(accent, 0.33, 0.07) },
                    play_text: if dark { ink } else { tone(accent, 0.96, 0.04) },
                    join: (!dark).then(|| (tone(accent, 0.91, 0.02), ink)),
                }
            }
            Look::Green if dark => Colours {
                paint: Some(hex(0xa6d593)),
                title: hex(0x16301a),
                text: hex(0x16301a),
                play: hex(0xb4e29c),
                play_text: hex(0x16301a),
                join: None,
            },
            Look::Green => Colours {
                paint: Some(hex(0x7addcf)),
                title: hex(0x06403a),
                text: hex(0x06302b),
                play: hex(0x06403a),
                play_text: hex(0xd3fff5),
                join: Some((hex(0xd3e6e2), hex(0x06302b))),
            },
            Look::Glossy => Colours {
                paint: None,
                title: hex(0xfff6e4),
                text: hex(0xfff6e4),
                play: hex(0xffb02e),
                play_text: hex(0x2a1600),
                join: Some((hex(0x12402c), hex(0xfff6e4))),
            },
        }
    }

    fn css(&self) -> String {
        let rgb = |c: Rgb| {
            let [r, g, b] = c.map(|v| (v * 255.0).round());
            format!("rgb({r},{g},{b})")
        };
        let (join, join_text) = match self.join {
            Some((fill, label)) => (rgb(fill), rgb(label)),
            None => ("alpha(@window_fg_color, .1)".into(), "@window_fg_color".into()),
        };
        [
            ("title", rgb(self.title)),
            ("text", rgb(self.text)),
            ("play", rgb(self.play)),
            ("play_text", rgb(self.play_text)),
            ("join", join),
            ("join_text", join_text),
        ]
        .map(|(name, value)| format!("@define-color landing_{name} {value};\n"))
        .concat()
    }
}

fn hex(c: u32) -> Rgb {
    [c >> 16, c >> 8 & 0xff, c & 0xff].map(|v| f64::from(v) / 255.0)
}

/// Where everything is, for a page this size with the bar `t` of the way open.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Layout {
    art: Rect,
    /// The text's bottom left corner; it grows upwards from here.
    text: (f64, f64),
    paint: Rect,
    field: Rect,
    go: Rect,
    result: Rect,
}

impl Layout {
    /// Drawn for 1024x754 under the header bar. `go` and `join` are the widths
    /// the two buttons want, which a long translation or large text raises.
    /// `text` is the size of the whole block of it.
    fn at(w: f64, h: f64, t: f64, go: f64, join: f64, text: (f64, f64), art: &Art) -> Layout {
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
        // of it instead of putting text on top of it. The same goes for the
        // paint; the logo's own shape starts a little inside its square.
        let scale = (w / 1024.0).min(h / 754.0).clamp(0.7, 1.6);
        let [logo_left, logo_top, logo_side] = character::LOGO;
        let (wider, taller) = Art::growth((text.0.min(w - 2.0 * side), text.1));
        let paint_right = side + art.right * wider;
        let art_closed = (w - (1024.0 - logo_left) * scale)
            .max(join_x + join - 18.0)
            .max(paint_right + 12.0 - 0.06 * logo_side * scale);
        let art_open = (art_closed + 290.0 * scale).max(side + bar_w + 36.0);

        let round = |r: Rect| (r.0.round(), r.1.round(), r.2.round(), r.3.round());
        // Whole pixels throughout: text drawn between two of them left rows of
        // itself behind on the background as it slid.
        let rise = 120.0 * t;
        Layout {
            // It grows out of the top left corner of Play, and the text's distance
            // to the buttons with it, so that the one stays round the other.
            paint: round((
                side + Art::CORNER.0 * wider,
                buttons - rise + Art::CORNER.1 * taller,
                art.size.0 * wider,
                art.size.1 * taller,
            )),
            art: round((mix(art_closed, art_open), logo_top * scale, logo_side * scale, logo_side * scale)),
            text: (side, (buttons - 33.0 * taller - rise).round()),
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

    /// Where the games played before go with the bar closed: in the middle of
    /// what is empty above the paint and left of the logo. `None` when that is
    /// less than `least`, and never wider than `most`.
    fn played(&self, least: f64, most: f64, height: f64, rtl: bool) -> Option<Rect> {
        let room = self.paint.1 - 2.0 * AROUND - height;
        if room < 0.0 {
            return None;
        }
        let y = (AROUND + room / 2.0).round();
        // In a narrow window the paint pushes the logo out of it, so the bar's
        // width is a limit as well.
        let width = (self.logo_edge(y + height, rtl) - AROUND - self.text.0).min(most).min(self.result.2);
        (width >= least).then_some((self.text.0, y, width.floor(), height))
    }

    /// The left edge of the logo's own shape at `y`, a leaning line inside its
    /// square: a fifth of the way in at the top and hardly at all lower down.
    ///
    /// Right to left the logo changes sides and is not turned round, so what is
    /// next to the cards is its other edge, which is at its widest near the top.
    fn logo_edge(&self, y: f64, rtl: bool) -> f64 {
        if rtl {
            return self.art.0 + self.art.2 * 0.026;
        }
        let down = ((y - self.art.1) / self.art.3).clamp(0.027, 0.794);
        self.art.0 + self.art.2 * (0.204 - (down - 0.027) * 0.231)
    }
}

/// `colour` as OKLab lightness, a and b.
fn to_oklab(c: Rgb) -> Rgb {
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
fn from_oklab([l, a, b]: Rgb) -> Rgb {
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
fn contrast(a: Rgb, b: Rgb) -> f64 {
    let luminance = |c: Rgb| {
        let [r, g, b] = c.map(linear);
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// The accent, moved away from `background` only until one can be read on the
/// other.
///
/// Adwaita's own `@accent_color` is made for this and goes much further: it
/// turns every accent into a pastel, which at this size is no longer the colour
/// somebody chose. 4.5:1 is WCAG's figure for body text, and the paint's shading
/// takes up to a tenth of the contrast away again.
fn readable(accent: Rgb, background: Rgb) -> Rgb {
    const ENOUGH: f64 = 5.0;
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

/// `colour`'s hue at another lightness, with no more than `chroma` of it.
fn tone(colour: Rgb, lightness: f64, chroma: f64) -> Rgb {
    let [_, a, b] = to_oklab(colour);
    let keep = chroma / a.hypot(b).max(chroma);
    from_oklab([lightness, a * keep, b * keep])
}

fn channels(c: gdk::RGBA) -> Rgb {
    [c.red(), c.green(), c.blue()].map(f64::from)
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
    /// Roblox's badge for a creator it has checked.
    Verified,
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
    /// The logo again, solid and with the player's character on it.
    character: character::View,
    /// The character in Frostbite's sleigh.
    rider: character::View,
    paint: gtk::Picture,
    text: gtk::Box,
    played: Slideshow,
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
        /// The logo, and how many pixels across it was drawn.
        pub(super) logo: RefCell<Option<(i32, gdk::Texture)>>,
        /// Only with Frostbite, and where there is room for it.
        pub(super) sleigh: RefCell<Option<Sleigh>>,
        pub(super) sleigh_at: Cell<Option<graphene::Rect>>,
        /// The row of each of `games`, in the same order.
        pub(super) shown: RefCell<Vec<gtk::Button>>,
        pub(super) power: std::cell::OnceCell<gio::PowerProfileMonitor>,
        /// The profile whose player was asked for, and whether for one in 3D.
        pub(super) player_of: RefCell<Option<(PathBuf, bool)>>,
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
        /// Read once: a launcher left open over midnight keeps its look.
        pub(super) month: Cell<u32>,
        /// The paint's colours, for the sheet to use by name.
        pub(super) colours: gtk::CssProvider,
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
        pub(super) fn paint(&self) -> &'static Art {
            Look::of(self.month.get()).art(adw::StyleManager::default().is_dark())
        }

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
                let solid = self.parts.get().is_some_and(|p| p.character.is_solid());
                if let Some(logo) = (!solid).then(|| self.logo(f64::from(at.width()))).flatten() {
                    snapshot.append_texture(&logo, &at);
                }
            }
            let sleigh = self.sleigh.borrow();
            let mut next = self.obj().first_child();
            while let Some(child) = next {
                self.obj().snapshot_child(&child, snapshot);
                // On the solid logo and around its rider, but under the cards.
                if let (Some(p), Some(sleigh), Some(at)) = (self.parts.get(), &*sleigh, self.sleigh_at.get()) {
                    if child == p.character {
                        sleigh.draw_back(snapshot, &at, p.rider.is_solid());
                    } else if child == p.rider {
                        sleigh.draw_front(snapshot, &at);
                    }
                }
                next = child.next_sibling();
            }
        }

        fn measure(&self, orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let text = self.parts.get().map_or(0, |p| p.text.measure(orientation, -1).0);
            let gap = 33.0 * Art::growth((0.0, f64::from(text))).1;
            // The sides and foot of the smallest layout, and the buttons.
            let (least, wanted) = match orientation {
                gtk::Orientation::Horizontal => {
                    let wants = |w: &gtk::Button, least: i32| w.measure(orientation, -1).1.max(least);
                    let buttons = self.parts.get().map_or(0, |p| wants(&p.go, 130) + 12 + wants(&p.join, 112));
                    (text.max(buttons) + 48, 1024)
                }
                _ => (text + gap.ceil() as i32 + BUTTON_HEIGHT as i32 + 24 + 12, 754),
            };
            (least, wanted.max(least), -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let Some(p) = self.parts.get() else { return };
            let wants = |w: &gtk::Widget| f64::from(w.measure(gtk::Orientation::Horizontal, -1).1);
            let (go, join) = (wants(p.go.upcast_ref()), wants(p.join.upcast_ref()));
            let text_w = wants(p.text.upcast_ref());
            let text_h = f64::from(p.text.measure(gtk::Orientation::Vertical, -1).1);
            let at = |t| Layout::at(f64::from(width), f64::from(height), t, go, join, (text_w, text_h), self.paint());
            // Placed as if the bar were closed: it fades and does not move.
            let shut = at(0.0);
            let at = at(self.t.get());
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
            let closed = if rtl { f64::from(width) - shut.art.2 - shut.art.0 } else { shut.art.0 };
            let (x, y, side, _) = at.art;
            let x = if rtl { f64::from(width) - side - x } else { x };
            let logo = graphene::Rect::new(x as f32, y as f32, side as f32, side as f32);
            let sleigh = sleigh::on_logo(&logo, closed as f32, width as f32);
            self.sleigh_at.set(sleigh);
            p.rider.set_child_visible(sleigh.is_some());
            if let Some(at) = sleigh {
                let ([x, y, w, h], page) = character::place_rider(at.x().into(), at.y().into(), at.width().into());
                p.rider.set_region(page);
                // Not turned round right to left: the sleigh is not either.
                let to = gsk::Transform::new().translate(&graphene::Point::new(x as f32, y as f32));
                p.rider.measure(gtk::Orientation::Horizontal, -1);
                p.rider.allocate(w as i32, h as i32, -1, Some(to));
            }
            // One size whatever the bar does, so that opening it only moves it.
            let character = character::place([closed, shut.art.1, shut.art.2], width.into(), height.into());
            p.character.set_child_visible(character.is_some());
            if let Some(((x, y, w, h), region)) = character {
                p.character.set_region(region);
                put(p.character.upcast_ref(), (x + at.art.0 - shut.art.0, y, w, h));
            }
            // Turned round as well: it is cut off where the window's edge is.
            let (x, y, w, h) = at.paint;
            let (x, turn) = if rtl { (f64::from(width) - x, -1.0) } else { (x, 1.0) };
            let to = gsk::Transform::new().translate(&graphene::Point::new(x as f32, y as f32)).scale(turn, 1.0);
            p.paint.allocate(w as i32, h as i32, -1, Some(to));
            let text_w = text_w.min(f64::from(width) - 2.0 * at.text.0);
            let text_h = f64::from(p.text.measure(gtk::Orientation::Vertical, text_w as i32).1);
            put(p.text.upcast_ref(), (at.text.0, at.text.1 - text_h, text_w, text_h));
            let (least, most, ..) = p.played.measure(gtk::Orientation::Horizontal, -1);
            let tall = p.played.measure(gtk::Orientation::Vertical, -1).1;
            let played = shut.played(least.into(), most.into(), tall.into(), rtl);
            let played = played.filter(|_| !p.played.is_empty());
            p.played.set_child_visible(played.is_some());
            if let Some(played) = played {
                put(p.played.upcast_ref(), played);
            }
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
    pub fn new(note: &gtk::Label, config: Rc<RefCell<ShellConfig>>) -> Page {
        let page: Page = glib::Object::new();
        let _ = page.imp().config.set(config);
        page.add_css_class("landing");
        page.set_overflow(gtk::Overflow::Hidden);

        page.imp().month.set(branding::month());

        let css = gtk::CssProvider::new();
        css.load_from_string(&[CSS, played::CSS].concat());
        for css in [&css, &page.imp().colours] {
            gtk::style_context_add_provider_for_display(
                &WidgetExt::display(&page),
                css,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }

        // Empty: it holds the logo's place, and the page draws the logo there itself.
        let art = adw::Bin::builder().can_target(false).accessible_role(gtk::AccessibleRole::Presentation).build();
        let paint = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Fill)
            .can_target(false)
            .css_classes(["landing-paint"])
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
        field.add_overlay(&join);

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

        let played = Slideshow::new();
        let character = character::View::new(character::Scene::Logo(branding::current()), crate::live::any_running);
        let rider = character::View::new(character::Scene::Sleigh, crate::live::any_running);
        // In this order, so Play is drawn over the field it slides into.
        art.set_parent(&page);
        character.set_parent(&page);
        rider.set_parent(&page);
        let weak = page.downgrade();
        rider.connect_visible_notify(move |rider| {
            if let Some(page) = weak.upgrade().filter(|_| rider.has_failed()) {
                page.show_picture();
            }
        });
        paint.set_parent(&page);
        text.set_parent(&page);
        played.set_parent(&page);
        result.set_parent(&page);
        field.set_parent(&page);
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
        let parts = Parts {
            art,
            character,
            rider,
            paint,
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

        let click = gtk::GestureClick::new();
        let weak = page.downgrade();
        click.connect_released(move |_, _, x, y| {
            if let Some(page) = weak.upgrade().filter(|page| page.imp().open.get() && !page.is_on_bar(x, y)) {
                page.collapse();
            }
        });
        page.add_controller(click);

        // Both can change while this is open, and the monitor only learns what
        // the desktop is set to a moment after it is made.
        let power = gio::PowerProfileMonitor::get_default();
        let weak = page.downgrade();
        power.connect_power_saver_enabled_notify(move |_| {
            if let Some(page) = weak.upgrade() {
                page.show_player();
            }
        });
        let _ = page.imp().power.set(power);
        let weak = page.downgrade();
        page.settings().connect_gtk_enable_animations_notify(move |_| {
            if let Some(page) = weak.upgrade() {
                page.show_player();
            }
        });

        // The accent and light or dark can both change while this is open.
        page.connect_map(|page| page.colour());
        let weak = page.downgrade();
        adw::StyleManager::default().connect_notify_local(None, move |_, _| {
            let weak = weak.clone();
            // After the new sheet has been applied, since it is read back.
            glib::idle_add_local_once(move || {
                if let Some(page) = weak.upgrade() {
                    page.colour();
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

    /// Put this month's paint, and the colours that go with it, on the page.
    fn colour(&self) {
        let (imp, picture) = (self.imp(), &self.parts().paint);
        let dark = adw::StyleManager::default().is_dark();
        let colours = Colours::of(Look::of(imp.month.get()), dark, channels(WidgetExt::color(picture)));
        imp.colours.load_from_string(&colours.css());
        picture.set_paintable(imp.paint().painted(colours.paint).as_ref());
        self.queue_allocate();
    }

    /// Say which Roblox Play starts, now and whenever the store or the profile
    /// changes, and show what the profile has played.
    pub fn describe(&self) {
        self.parts().roblox.set_text(&roblox_line(&self.config().borrow()));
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
        let dir = (in_sleigh || solid).then(|| profile::dir(&self.config().borrow().profile).ok()).flatten();
        let asked = dir.map(|dir| (dir, solid));
        if imp.player_of.replace(asked.clone()) == asked {
            return;
        }
        if !in_sleigh {
            character.clear();
        }
        self.parts().rider.clear();
        if asked.is_none() {
            return;
        }
        imp.user.set(None);
        if !in_sleigh {
            // First, because asking for the character takes the login.
            if !character.can_draw() {
                return;
            }
            return self.load_player(avatar_3d::load, |page, avatar| {
                if let Some(avatar) = avatar {
                    page.parts().character.show_avatar(avatar);
                }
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
        self.load_player(avatar_3d::load, |page, avatar| {
            let rider = &page.parts().rider;
            match avatar.filter(|_| !rider.has_failed()) {
                Some(avatar) => rider.show_avatar(avatar),
                None => page.show_picture(),
            }
        });
    }

    /// Roblox's picture of the player in the sleigh, where 3D does not work.
    fn show_picture(&self) {
        self.load_player(sleigh::rider, |page, rider| {
            if let Some(sleigh) = page.imp().sleigh.borrow_mut().as_mut() {
                sleigh.rider = rider;
            }
            page.queue_draw();
        });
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
            let _ = self.activate_action("win.launch", None);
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
                place: played.place,
                name,
                creator: played.creator.clone(),
                icon: cards.icon(played.universe),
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
            let image = gtk::Image::from_paintable(Some(icon));
            image.set_pixel_size(44);
            image.set_accessible_role(gtk::AccessibleRole::Presentation);
            image.upcast()
        });
        let about = gtk::Box::builder().spacing(5).css_classes(["landing-dim"]).build();
        if !game.creator.is_empty() {
            let creator = gtk::Label::new(Some(&game.creator));
            creator.set_ellipsize(pango::EllipsizeMode::End);
            about.append(&creator);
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
            about.append(&gtk::Label::new(Some(&format!("{dot}{liked}% liked"))));
        }
        if let Some(seconds) = self.seconds_played(game.universe) {
            let dot = if about.first_child().is_none() { "" } else { "·  " };
            about.append(&gtk::Label::new(Some(&format!("{dot}{} played", play_history::time_played(seconds)))));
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
    fn the_paint_goes_round_with_the_months() {
        use Look::*;
        for (month, look) in (1..=12).zip([Accent, Green, Accent, Glossy].into_iter().cycle()) {
            assert_eq!(Look::of(month), look, "{month}");
            let (light, dark) = if look == Glossy { (&GLOSSY, &GLOSSY) } else { (&FLAT, &LUMP) };
            assert!(std::ptr::eq(look.art(false), light), "{month}");
            assert!(std::ptr::eq(look.art(true), dark), "{month}");
        }
    }

    /// GNOME's nine accents, in dark and in light. The paint behind the text is
    /// up to a twentieth lighter or darker than its colour.
    #[test]
    fn every_accent_can_be_read_in_dark_and_in_light() {
        let accents =
            [0x9141ac, 0x3584e4, 0x2190a4, 0x3a944a, 0xc88800, 0xed5b00, 0xe62d42, 0xd56199, 0x6f8396].map(hex);
        for accent in accents {
            for dark in [false, true] {
                let c = Colours::of(Look::Accent, dark, accent);
                let paint = c.paint.unwrap();
                for shade in [0.95, 1.05] {
                    let paint = paint.map(|v| (v * shade).min(1.0));
                    assert!(contrast(paint, c.text) >= 4.5, "{accent:?}, dark {dark}");
                }
                assert!(contrast(c.play, c.play_text) >= 4.5, "{accent:?}, dark {dark}");
                assert!(c.join.is_none_or(|(fill, label)| contrast(fill, label) >= 4.5), "{accent:?}");
                assert!(contrast(paint, c.text) < 5.2 || paint == accent, "{accent:?} moved further than it had to");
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
        let closed = Layout::at(1024.0, 754.0, 0.0, 0.0, 0.0, Art::TEXT, &LUMP);
        assert_eq!(closed.go, (64.0, 644.0, 130.0, 46.0));
        assert_eq!(closed.field, (206.0, 644.0, 112.0, 46.0));
        assert_eq!(closed.art, (390.0, 16.0, 1080.0, 1080.0));
        assert_eq!(closed.text, (64.0, 611.0));
        assert_eq!(closed.paint, (-8.0, 408.0, 412.0, 244.0));
        let open = Layout::at(1024.0, 754.0, 1.0, 0.0, 0.0, Art::TEXT, &LUMP);
        assert_eq!(open.field, (64.0, 104.0, 580.0, 62.0));
        assert_eq!(open.go, (528.0, 112.0, 108.0, 46.0));
        assert_eq!(open.art.0, 680.0);
    }

    #[test]
    fn the_cards_fit_the_designed_size_and_not_a_small_one() {
        let at = |w, h| Layout::at(w, h, 0.0, 0.0, 0.0, Art::TEXT, &LUMP).played(300.0, 430.0, 210.0, false);
        assert!(at(1024.0, 754.0).is_some());
        assert_eq!(at(320.0, 754.0), None);
        assert_eq!(at(1024.0, 480.0), None);
        // The logo is out of a window this narrow, and the cards are not.
        assert_eq!(at(360.0, 754.0).map(|cards| (cards.0, cards.2)), Some((24.0, 312.0)));
    }

    #[test]
    fn nothing_overlaps_or_leaves_the_page_at_any_size() {
        for w in (320..2600).step_by(40) {
            for h in (300..1500).step_by(50) {
                let (w, h) = (f64::from(w), f64::from(h));
                let shut = Layout::at(w, h, 0.0, 0.0, 0.0, Art::TEXT, &LUMP);
                assert!(shut.go.0 + shut.go.2 < shut.field.0, "{w}x{h}");
                assert!(shut.field.0 + shut.field.2 <= w, "{w}x{h}");
                // The logo's own shape starts a little inside its square.
                assert!(shut.art.0 + 0.06 * shut.art.2 >= shut.field.0 + shut.field.2, "{w}x{h}");
                let open = Layout::at(w, h, 1.0, 0.0, 0.0, Art::TEXT, &LUMP);
                assert!(open.field.0 + open.field.2 <= w, "{w}x{h}");
                assert!(open.go.0 >= open.field.0 && open.go.0 + open.go.2 <= open.field.0 + open.field.2);
                assert!(open.art.0 >= open.field.0 + open.field.2, "{w}x{h}");
                // The cards, with the text at its usual size and at twice it.
                let large = (2.0 * Art::TEXT.0, 2.0 * Art::TEXT.1);
                for (text, rtl) in [(Art::TEXT, false), (large, false), (Art::TEXT, true)] {
                    let shut = Layout::at(w, h, 0.0, 0.0, 0.0, text, &LUMP);
                    let Some(cards) = shut.played(300.0, 430.0, 210.0, rtl) else { continue };
                    // The paint reaches higher than the text.
                    assert!(shut.paint.1 <= shut.text.1 - text.1, "{w}x{h}");
                    assert!(cards.1 >= AROUND && cards.1 + cards.3 + AROUND <= shut.paint.1, "{w}x{h}");
                    assert!((300.0..=430.0).contains(&cards.2), "{w}x{h}");
                    assert!(cards.0 + cards.2 <= w - cards.0, "{w}x{h}");
                    // The logo leans away to the right going up, so its edge at
                    // the foot of the cards is the nearest it comes.
                    assert!(cards.0 + cards.2 + AROUND <= shut.logo_edge(cards.1 + cards.3, rtl), "{w}x{h}");
                }
            }
        }
    }

    /// From less text than the mockup's to a long status at twice the size.
    #[test]
    fn the_paint_stays_round_the_text_and_off_the_logo() {
        for art in [&FLAT, &LUMP, &GLOSSY] {
            for (w, h) in [(360.0, 420.0), (820.0, 634.0), (1024.0, 754.0), (2560.0, 1400.0)] {
                for text in [(150.0, 100.0), Art::TEXT, (259.0, 122.0), (480.0, 170.0), (640.0, 260.0)] {
                    let at = Layout::at(w, h, 0.0, 0.0, 0.0, text, art);
                    let shown = text.0.min(w - 2.0 * at.text.0);
                    let (wider, taller) = Art::growth((shown, text.1));
                    assert!((0.79..1.26).contains(&(wider / taller)), "{text:?} pulls it out of shape");
                    // The block it was drawn round, where that is now, holds the text.
                    assert!(Art::TEXT.0 * wider >= shown - 1.0, "{text:?} in {w}x{h}");
                    let top = at.go.1 - (33.0 + Art::TEXT.1) * taller;
                    assert!(at.text.1 - text.1 >= top - 1.0, "{text:?} in {w}x{h}");
                    assert!(at.art.0 + 0.06 * at.art.2 >= at.text.0 + art.right * wider, "{text:?} in {w}x{h}");
                }
            }
        }
    }

    #[test]
    fn the_roblox_line_is_short_and_dated_only_when_that_is_known() {
        assert_eq!(with_date("2.749.0.1427", Some("16 Dec 2026")), "Roblox 2.749  ·  updated 16 Dec 2026");
        assert_eq!(with_date("2.749.0.1427", None), "Roblox 2.749");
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
        page.imp().player_of.replace(Some((dir, true)));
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
