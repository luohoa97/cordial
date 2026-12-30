//! Snow falling on the launcher on Frostbite days, behind the words and the games,
//! and what of it lies on the shelf. How many flakes there are, their size, speed and
//! where they fade are close to those on claude.ai in December. The snow on the logo
//! is a picture, in `sleigh.rs`.

use std::cell::{Cell, OnceCell};
use std::time::Duration;

use libadwaita::gtk::{self, cairo, gdk, glib, graphene, gsk};
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

use crate::live_settings;

/// Seconds between two frames, as for the character on the logo.
const APART: f64 = 0.029;
/// Seconds it takes to begin and to stop.
const FADE: f64 = 1.5;
/// How often to look whether the game is still running.
const LOOK_AGAIN: Duration = Duration::from_secs(2);
/// One flake for so many square pixels, and never more than this.
const ROOM: f32 = 7000.0;
const MOST: usize = 260;

/// Of the flakes and of what lies on the shelf: white for dark pages, and for light ones
/// blues that can be seen there.
const COLOURS: [[[f64; 3]; 2]; 2] = [[[1.0; 3], [0.92, 0.95, 1.0]], [[0.55, 0.7, 0.92], [0.8, 0.88, 0.97]]];
/// Each flake has one of so many shapes.
const SHAPES: usize = 5;
/// One piece of the snow on the shelf, which repeats, in pixels. This high once it has
/// all built up.
const BANK: (i32, i32) = (420, 22);

struct Flake {
    x: f32,
    y: f32,
    across: f32,
    alpha: f32,
}

/// Where flake `n` is after `t` seconds on a page of this size. Worked out anew each
/// time, so a resize needs nothing and nothing is kept for each flake.
fn flake(n: usize, t: f64, (w, h): (f32, f32)) -> Flake {
    // Steps by these spread the flakes evenly without looking like a grid.
    let spread = |by: f64| (n as f64 * by).fract();
    // More of them are far away: small, faint and slow.
    let near = spread(0.438_579).powf(1.5);
    let across = 3.0 + 2.5 * near;
    let (width, height) = (f64::from(w), f64::from(h) + 2.0 * across);
    let fallen = spread(0.754_878) + t * (24.0 + 26.0 * near) / height;
    // Another column each time it starts again.
    let column = (spread(0.569_840) + fallen.floor() * 0.618_034).fract();
    let sway = (t * (0.35 + 0.4 * spread(0.819_173)) + n as f64).sin() * (4.0 + 6.0 * near);
    let (down, ends) = (fallen.fract(), |at: f64| (at / 0.08).clamp(0.0, 1.0));
    Flake {
        x: (column * width + sway) as f32,
        y: (down * height - across) as f32,
        across: across as f32,
        // They come out of nothing at the top, and get fewer further down.
        alpha: ((0.55 + 0.4 * near) * ends(down) * ends(0.45 + 0.5 * spread(0.671_043) - down)) as f32,
    }
}

/// A picture `scale` times as large as it is shown, in `colour`.
fn picture(
    (w, h): (i32, i32),
    scale: i32,
    [r, g, b]: [f64; 3],
    draw: impl Fn(&cairo::Context) -> Result<(), cairo::Error>,
) -> Result<gdk::Texture, Box<dyn std::error::Error>> {
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w * scale, h * scale)?;
    {
        let cr = cairo::Context::new(&surface)?;
        cr.scale(scale.into(), scale.into());
        cr.set_source_rgb(r, g, b);
        draw(&cr)?;
    }
    let stride = surface.stride() as usize;
    let bytes = glib::Bytes::from(&*surface.data()?);
    let format = gdk::MemoryFormat::B8g8r8a8Premultiplied;
    Ok(gdk::MemoryTexture::new(w * scale, h * scale, format, &bytes, stride).upcast())
}

/// An uneven fleck, longer one way than the other.
fn fleck(shape: usize, colour: [f64; 3]) -> Result<gdk::Texture, Box<dyn std::error::Error>> {
    picture((8, 8), 2, colour, |cr| {
        let turned = shape as f64 * 1.3;
        for corner in 0..6 {
            let at = f64::from(corner) * std::f64::consts::TAU / 6.0;
            let out = 3.3 + 0.7 * (shape as f64 * 2.1 + f64::from(corner) * 2.6).sin();
            let (x, y) = (out * at.cos(), 0.65 * out * at.sin());
            cr.line_to(4.0 + x * turned.cos() - y * turned.sin(), 4.0 + x * turned.sin() + y * turned.cos());
        }
        cr.fill()
    })
}

/// How deep the snow on the shelf is, from 0 to 1. It repeats after [`BANK`]'s width.
fn depth(x: f64) -> f64 {
    let wave = |times: f64, begins: f64| (x / f64::from(BANK.0) * std::f64::consts::TAU * times + begins).sin();
    0.6 + 0.2 * wave(2.0, 0.4) + 0.12 * wave(5.0, 2.0) + 0.08 * wave(11.0, 1.1)
}

/// How much of that is up from behind the shelf after `t` seconds: a few mounds at first,
/// and half of the rest after a minute and a half.
fn built_up(t: f64) -> f64 {
    1.0 - 0.6 * (-t / 130.0).exp()
}

fn bank(colour: [f64; 3]) -> Result<gdk::Texture, Box<dyn std::error::Error>> {
    picture(BANK, 2, colour, |cr| {
        let (w, h) = (f64::from(BANK.0), f64::from(BANK.1));
        cr.move_to(0.0, h);
        for x in 0..=BANK.0 {
            cr.line_to(x.into(), h * (1.0 - depth(x.into())));
        }
        cr.line_to(w, h);
        cr.fill()
    })
}

struct Pictures {
    flecks: Vec<gdk::Texture>,
    bank: gdk::Texture,
}

fn pictures([flakes, lying]: [[f64; 3]; 2]) -> Result<Pictures, Box<dyn std::error::Error>> {
    let flecks = (0..SHAPES).map(|shape| fleck(shape, flakes)).collect::<Result<_, _>>()?;
    Ok(Pictures { flecks, bank: bank(lying)? })
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Snow {
        /// One set for each of [`COLOURS`].
        pictures: OnceCell<Option<[Pictures; 2]>>,
        /// The top of the shelf, if the page has one.
        pub(super) shelf: Cell<Option<f32>>,
        t: Cell<f64>,
        /// The time of the last frame, in microseconds.
        last: Cell<Option<i64>>,
        /// From nothing to all of it.
        strength: Cell<f64>,
        falling: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Snow {
        const NAME: &'static str = "CordialSnow";
        type Type = super::Snow;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Snow {}

    impl WidgetImpl for Snow {
        fn map(&self) {
            self.parent_map();
            self.fall();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let made = || {
                let [white, blue] = COLOURS.map(|colours| pictures(colours).ok());
                Some([white?, blue?])
            };
            let Some([white, blue]) = self.pictures.get_or_init(made) else { return };
            let words = WidgetExt::color(&*obj);
            let Pictures { flecks, bank } = if words.red() + words.green() + words.blue() > 1.5 { white } else { blue };
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            for n in 0..((w * h / ROOM) as usize).min(MOST) {
                let Flake { x, y, across, alpha } = flake(n, self.t.get(), (w, h));
                snapshot.push_opacity(f64::from(alpha) * self.strength.get());
                let at = graphene::Rect::new(x, y, across, across);
                snapshot.append_scaled_texture(&flecks[n % SHAPES], gsk::ScalingFilter::Trilinear, &at);
                snapshot.pop();
            }
            if let Some(top) = self.shelf.get() {
                let (across, deep) = (BANK.0 as f32, BANK.1 as f32);
                let top = top - deep * built_up(self.t.get()) as f32;
                snapshot.push_opacity(self.strength.get());
                for n in 0..(w / across).ceil() as usize {
                    let at = graphene::Rect::new(n as f32 * across, top, across, deep);
                    snapshot.append_scaled_texture(bank, gsk::ScalingFilter::Linear, &at);
                }
                snapshot.pop();
            }
        }
    }

    impl Snow {
        fn fall(&self) {
            let obj = self.obj();
            if self.falling.get() || !obj.is_mapped() {
                return;
            }
            self.falling.set(true);
            if live_settings::any_running() {
                let weak = obj.downgrade();
                glib::timeout_add_local_once(LOOK_AGAIN, move || {
                    if let Some(snow) = weak.upgrade() {
                        snow.imp().falling.set(false);
                        snow.imp().fall();
                    }
                });
                return;
            }
            self.last.set(None);
            obj.add_tick_callback(|snow, clock| snow.imp().tick(clock.frame_time()));
        }

        /// While a game runs it stops, so that the game has the graphics card to itself.
        fn tick(&self, now: i64) -> glib::ControlFlow {
            let passed = self.last.get().map_or(APART, |last| (now - last) as f64 / 1e6);
            let stops = live_settings::any_running();
            if !self.obj().is_mapped() || stops && self.strength.get() == 0.0 {
                self.falling.set(false);
                self.fall();
                return glib::ControlFlow::Break;
            }
            if passed >= APART {
                self.last.set(Some(now));
                // At most 0.1 s, so that it goes on where it stopped.
                let passed = passed.min(0.1);
                self.t.set(self.t.get() + passed);
                let by = if stops { -passed } else { passed } / FADE;
                self.strength.set((self.strength.get() + by).clamp(0.0, 1.0));
                self.obj().queue_draw();
            }
            glib::ControlFlow::Continue
        }
    }
}

glib::wrapper! {
    pub struct Snow(ObjectSubclass<imp::Snow>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Snow {
    pub fn new() -> Snow {
        glib::Object::builder()
            .property("can-target", false)
            .property("visible", false)
            .property("accessible-role", gtk::AccessibleRole::Presentation)
            .build()
    }

    /// Where the shelf begins, for the snow that lies on it.
    pub fn set_shelf(&self, top: Option<f32>) {
        self.imp().shelf.set(top);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flake_that_can_be_seen_never_jumps() {
        let page = (1024.0, 754.0);
        for n in 0..MOST {
            let mut before = flake(n, 0.0, page);
            for step in 1..4000 {
                let now = flake(n, f64::from(step) * APART, page);
                let moved = (now.x - before.x).hypot(now.y - before.y);
                assert!((0.0..=1.0).contains(&now.alpha));
                assert!(before.alpha == 0.0 || moved < 2.0, "flake {n} jumped {moved} px at step {step}");
                before = now;
            }
        }
    }

    #[test]
    fn the_snow_on_the_shelf_has_no_seam() {
        assert!((depth(0.0) - depth(BANK.0.into())).abs() < 1e-9);
        assert!((0..BANK.0).all(|x| (0.0..=1.0).contains(&depth(x.into()))));
    }
}
