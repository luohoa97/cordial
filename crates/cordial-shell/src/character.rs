//! The launcher's logo in 3D, with the player's own Roblox character on it.
//!
//! [`View`] lies over the flat logo and shows nothing until it was given
//! something to show and has seen that the graphics card is quick enough.
//! Whatever goes wrong leaves the flat logo as it was.

mod entrance;
mod fetch;
mod gl;
mod logo;
mod look;
mod math;
mod model;
mod render;
mod riding;
mod rig;

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::c_int;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use libadwaita::gtk::{self, gdk, gio, glib};
use libadwaita::prelude::*;
use libadwaita::subclass::prelude::*;

pub use fetch::{files, is_robloxs, picture, Transport};
pub use logo::{stops, LOGO, TILT};
pub use model::{read, Avatar, Files};
pub use render::Scene;
pub use riding::{place as place_rider, CANVAS as SLEIGH};

use crate::version;
use entrance::ENTRANCE;
use render::{driver, Renderer};

/// How far left of the logo the picture begins, in pixels of the page this is
/// drawn for, 1024x754.
const MARGIN: f64 = 90.0;
/// The character's right and lower end on that page, and how much of either may
/// be cut off.
const FIGURE: [f64; 2] = [1010.0, 740.0];
const CUT: f64 = 12.0;

/// Seconds between two frames once the entrance is over. A little under 0.03,
/// or a 100 Hz screen would now and then wait for a fourth.
const APART: f64 = 0.029;
/// Frames drawn and timed before anything is seen. The first two do not count:
/// the driver is still taking everything in.
const TRIED: usize = 12;
const ENOUGH: Duration = Duration::from_millis(12);
/// Afterwards a frame is timed this often, because a larger window or another
/// program can make the graphics card too slow later. So many slow ones in a row
/// are too many: one alone may be a new size being set up.
const TIMED_EVERY: Duration = Duration::from_millis(500);
const TOO_LONG: Duration = Duration::from_millis(25);
const TOO_MANY: u32 = 6;
/// So many starts in a row that ended while the driver was being tried are a
/// driver that crashes. One may be somebody who stopped the launcher just then.
const CRASHES: usize = 2;
/// How often to look whether the game is still running.
const LOOK_AGAIN: Duration = Duration::from_secs(2);

/// `x, y, width, height` in the window, as `landing.rs` has them.
type Rect = (f64, f64, f64, f64);

/// Where the view goes in a page of this size with the logo's left, top and side
/// at `logo`, and which part of the 1024x754 page it then shows.
///
/// `None` where the character would be cut off, and right to left, where the
/// logo's other side is seen.
pub fn place(logo: [f64; 3], width: f64, height: f64) -> Option<(Rect, [f64; 4])> {
    let [x, y, side] = logo;
    let scale = side / LOGO[2];
    let left = (x - MARGIN * scale).max(0.0).floor();
    let region = [LOGO[0] + (left - x) / scale, LOGO[1] - y / scale, (width - left) / scale, height / scale];
    let whole = region[0] + region[2] >= FIGURE[0] - CUT && region[1] + region[3] >= FIGURE[1] - CUT;
    (x >= 0.0 && whole).then_some(((left, 0.0, width - left, height), region))
}

/// Whether to stay flat with this driver without trying it: it draws on the
/// processor, or it was too slow before.
fn is_slow(driver: &str, list: &Path) -> bool {
    let name = driver.to_lowercase();
    ["llvmpipe", "softpipe", "swrast", "swiftshader"].iter().any(|software| name.contains(software))
        || std::fs::read_to_string(list).is_ok_and(|list| list.lines().any(|line| line == entry(driver)))
}

/// With Cordial's version, so that every update tries again. The name alone need
/// not say when the driver is a new one: Mesa's version is not in it.
fn entry(driver: &str) -> String {
    format!("{} {driver}", version::VERSION)
}

fn remember_slow(driver: &str, list: &Path) {
    note(&entry(driver), list);
}

fn note(line: &str, list: &Path) {
    let known = std::fs::read_to_string(list).unwrap_or_default();
    let folder = list.parent().map_or(Ok(()), std::fs::create_dir_all);
    if let Err(e) = folder.and_then(|()| std::fs::write(list, format!("{known}{line}\n"))) {
        tracing::debug!(target: "window", "could not add to {}: {e}", list.display());
    }
}

/// A line in a file for as long as this lives, which is while the driver is
/// tried. A driver that crashes takes the launcher with it, and the line stays.
///
/// Only Cordial's version is in it: the driver's name is not known before OpenGL
/// was started, and that may be what crashes.
struct Mark(PathBuf);

impl Mark {
    fn new(list: PathBuf) -> Mark {
        note(version::VERSION, &list);
        Mark(list)
    }
}

impl Drop for Mark {
    fn drop(&mut self) {
        let known = std::fs::read_to_string(&self.0).unwrap_or_default();
        let before = known.trim_end().rfind('\n').map_or("", |end| &known[..=end]);
        let _ = if before.is_empty() { std::fs::remove_file(&self.0) } else { std::fs::write(&self.0, before) };
    }
}

/// One file for each view. The logo is done long before somebody sits in the
/// sleigh, and with one for both its good frames deleted the line of a crash there.
fn marks(scene: Scene) -> PathBuf {
    cordial_update::install::cache_root().join(match scene {
        Scene::Logo(_) => "unfinished-3d-starts",
        Scene::Sleigh => "unfinished-3d-sleigh-starts",
    })
}

fn has_crashed(marks: &Path) -> bool {
    let marks = std::fs::read_to_string(marks).unwrap_or_default();
    marks.lines().filter(|line| *line == version::VERSION).count() >= CRASHES
}

/// `Err` where this driver is known not to do.
fn usable(context: &gdk::GLContext) -> Result<(), String> {
    let name = driver(context)?;
    if is_slow(&name, &slow_list()) {
        return Err(format!("not with {name}"));
    }
    Ok(())
}

fn slow_list() -> PathBuf {
    cordial_update::install::cache_root().join("slow-3d-drivers")
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Doing {
    #[default]
    Nothing,
    Drawing,
    /// A game is running, and every frame counts there.
    Waiting,
}

/// Whether the graphics card is quick enough. The last two stay until a restart,
/// whatever is shown.
enum Verdict {
    /// Not known yet: how long each frame so far took.
    Timing(Vec<Duration>),
    /// It was, and how many timed frames in a row were too slow since.
    Good { slow: u32 },
    /// It is too slow, or something went wrong.
    Failed,
}

impl Default for Verdict {
    fn default() -> Verdict {
        Verdict::Timing(Vec::new())
    }
}

impl Verdict {
    /// Take in how long a frame took. `Err` once that is too slow.
    fn take(&mut self, took: Duration) -> Result<(), String> {
        match self {
            Verdict::Timing(times) => {
                times.push(took);
                if times.len() < TRIED {
                    return Ok(());
                }
                times.drain(..2);
                times.sort_unstable();
                let median = times[times.len() / 2];
                tracing::debug!(target: "window", "the 3D logo takes {median:?} a frame");
                if median > ENOUGH {
                    return Err(format!("{median:?} a frame is too slow"));
                }
                *self = Verdict::Good { slow: 0 };
            }
            Verdict::Good { slow } => {
                *slow = if took > TOO_LONG { *slow + 1 } else { 0 };
                if *slow >= TOO_MANY {
                    return Err(format!("it became too slow, {took:?} a frame"));
                }
            }
            Verdict::Failed => {}
        }
        Ok(())
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct View {
        pub(super) scene: OnceCell<Scene>,
        /// Whether there is something to show, and who sits on the logo, if anybody.
        /// Kept, because the window may lose its OpenGL and get it again.
        pub(super) wanted: Cell<bool>,
        pub(super) avatar: RefCell<Option<Avatar>>,
        pub(super) renderer: RefCell<Option<Renderer>>,
        pub(super) region: Cell<[f64; 4]>,
        /// In device pixels.
        size: Cell<(c_int, c_int)>,
        /// Seconds since the entrance began, and since the last frame.
        pub(super) t: Cell<f64>,
        since: Cell<f64>,
        /// The time of the last tick, in microseconds.
        last: Cell<Option<i64>>,
        doing: Cell<Doing>,
        pub(super) held: Cell<bool>,
        pub(super) busy: OnceCell<Box<dyn Fn() -> bool>>,
        pub(super) verdict: RefCell<Verdict>,
        /// The graphics card was too slow for the better light. Kept here, because
        /// the next character gets a new renderer.
        plain: Cell<bool>,
        /// When a frame was last timed.
        timed: Cell<Option<Instant>>,
        /// While the first frames are drawn.
        pub(super) mark: RefCell<Option<Rc<Mark>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for View {
        const NAME: &'static str = "CordialCharacterView";
        type Type = super::View;
        type ParentType = gtk::GLArea;
    }

    impl ObjectImpl for View {}

    impl WidgetImpl for View {
        fn realize(&self) {
            self.parent_realize();
            if let Some(e) = self.obj().error() {
                self.give_up(e.message());
            }
        }

        fn unrealize(&self) {
            self.forget_renderer();
            self.parent_unrealize();
        }

        fn map(&self) {
            self.parent_map();
            self.go();
        }

        fn unmap(&self) {
            self.mark.take();
            self.parent_unmap();
        }
    }

    impl GLAreaImpl for View {
        fn resize(&self, width: i32, height: i32) {
            self.size.set((width, height));
            self.parent_resize(width, height);
        }

        fn render(&self, context: &gdk::GLContext) -> glib::Propagation {
            if let Err(why) = self.draw(context) {
                self.give_up(&why);
            }
            glib::Propagation::Stop
        }
    }

    impl View {
        /// Start drawing, if there is something to draw and nothing against it.
        pub(super) fn go(&self) {
            let obj = self.obj();
            if !self.is_ready() || self.doing.get() != Doing::Nothing {
                return;
            }
            if self.is_busy() {
                self.doing.set(Doing::Waiting);
                let weak = obj.downgrade();
                glib::timeout_add_local_once(LOOK_AGAIN, move || {
                    if let Some(view) = weak.upgrade() {
                        view.imp().doing.set(Doing::Nothing);
                        view.imp().go();
                    }
                });
                return;
            }
            self.doing.set(Doing::Drawing);
            self.last.set(None);
            obj.add_tick_callback(|view, clock| view.imp().tick(clock.frame_time()));
        }

        fn is_ready(&self) -> bool {
            let stopped = self.held.get() || matches!(*self.verdict.borrow(), Verdict::Failed);
            self.obj().is_mapped() && self.wanted.get() && !stopped
        }

        fn is_busy(&self) -> bool {
            self.busy.get().is_some_and(|busy| busy())
        }

        fn tick(&self, now: i64) -> glib::ControlFlow {
            let obj = self.obj();
            if !self.is_ready() || self.is_busy() {
                self.mark.take();
                self.doing.set(Doing::Nothing);
                self.go();
                return glib::ControlFlow::Break;
            }
            if matches!(*self.verdict.borrow(), Verdict::Timing(_)) {
                obj.queue_render();
                return glib::ControlFlow::Continue;
            }
            // At most 0.1 s, so that it goes on where it stopped.
            let passed = self.last.replace(Some(now)).map_or(0.0, |last| (now - last) as f64 / 1e6).min(0.1);
            self.t.set(self.t.get() + passed);
            self.since.set(self.since.get() + passed);
            if self.t.get() < ENTRANCE || self.since.get() >= APART {
                self.since.set(0.0);
                obj.queue_render();
            }
            glib::ControlFlow::Continue
        }

        fn draw(&self, context: &gdk::GLContext) -> Result<(), String> {
            if matches!(*self.verdict.borrow(), Verdict::Timing(_)) {
                let scene = *self.scene.get().ok_or("no scene")?;
                self.mark.borrow_mut().get_or_insert_with(|| Rc::new(Mark::new(marks(scene))));
            }
            let mut renderer = self.renderer.borrow_mut();
            let renderer = match &mut *renderer {
                Some(renderer) => renderer,
                none => {
                    usable(context)?;
                    let avatar = self.avatar.borrow();
                    let scene = *self.scene.get().ok_or("no scene")?;
                    let made = none.insert(Renderer::new(context, avatar.as_ref(), scene)?);
                    if self.plain.get() {
                        made.cheapen();
                    }
                    made
                }
            };
            let started = Instant::now();
            renderer.draw(self.t.get(), self.region.get(), self.size.get())?;
            let mut verdict = self.verdict.borrow_mut();
            let trial = matches!(*verdict, Verdict::Timing(_));
            if !trial && self.timed.get().is_some_and(|at| at.elapsed() < TIMED_EVERY) {
                return Ok(());
            }
            renderer.finish();
            self.timed.set(Some(Instant::now()));
            verdict.take(started.elapsed()).or_else(|why| {
                // A plainer character before none, and it is timed anew.
                if renderer.cheapen() {
                    self.plain.set(true);
                    *verdict = if trial { Verdict::default() } else { Verdict::Good { slow: 0 } };
                    return Ok(());
                }
                let name = driver(context)?;
                // Later it is not the driver's fault, so the next start tries again.
                if trial {
                    remember_slow(&name, &slow_list());
                }
                Err(format!("{why} with {name}"))
            })?;
            // The logo's first frames look like the flat one, but nobody is in the
            // sleigh yet.
            if trial && matches!(self.scene.get(), Some(Scene::Sleigh)) {
                renderer.blank();
            }
            if trial && matches!(*verdict, Verdict::Good { .. }) {
                self.mark.take();
                let _ = std::fs::remove_file(marks(*self.scene.get().ok_or("no scene")?));
            }
            Ok(())
        }

        /// Leave it to the flat logo.
        pub(super) fn give_up(&self, why: &str) {
            if matches!(self.verdict.replace(Verdict::Failed), Verdict::Failed) {
                return;
            }
            tracing::debug!(target: "window", "no 3D logo: {why}");
            let weak = self.obj().downgrade();
            // Not in the middle of drawing, but before the next frame.
            glib::idle_add_local_full(glib::Priority::HIGH, move || {
                if let Some(view) = weak.upgrade() {
                    view.clear();
                }
                glib::ControlFlow::Break
            });
        }

        pub(super) fn forget_renderer(&self) {
            if let Some(renderer) = self.renderer.take() {
                self.obj().make_current();
                renderer.delete();
            }
        }
    }
}

glib::wrapper! {
    pub struct View(ObjectSubclass<imp::View>)
        @extends gtk::GLArea, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl View {
    /// It stands still while `busy` says so.
    pub fn new(scene: Scene, busy: impl Fn() -> bool + 'static) -> View {
        let view: View = glib::Object::builder()
            .property("auto-render", false)
            .property("can-target", false)
            .property("visible", false)
            .property("accessible-role", gtk::AccessibleRole::Presentation)
            .build();
        let _ = view.imp().scene.set(scene);
        let _ = view.imp().busy.set(Box::new(busy));
        // Quitting does not unmap anything.
        if let Some(app) = gio::Application::default() {
            let view = view.downgrade();
            app.connect_shutdown(move |_| drop(view.upgrade().and_then(|view| view.imp().mark.take())));
        }
        view
    }

    /// Whether it is worth getting a character for this: not where drawing it
    /// failed, or where the driver alone says that it would.
    pub fn can_draw(&self) -> bool {
        let imp = self.imp();
        let untried = matches!(&*imp.verdict.borrow(), Verdict::Timing(times) if times.is_empty());
        // Either's: from 26 December the character is on the logo again.
        let crashed = || {
            [Scene::Logo(crate::branding::Brand::Cordial), Scene::Sleigh]
                .iter()
                .any(|scene| has_crashed(&marks(*scene)))
        };
        if untried && crashed() {
            imp.give_up("the launcher crashed in it before");
        } else if untried {
            let scene = *imp.scene.get().expect("set in `new`");
            let _mark = imp.mark.borrow().clone().unwrap_or_else(|| Rc::new(Mark::new(marks(scene))));
            let context = self.display().create_gl_context().and_then(|context| {
                context.realize()?;
                Ok(context)
            });
            let tried = context.map_err(|e| e.to_string()).and_then(|context| usable(&context));
            gdk::GLContext::clear_current();
            if let Err(why) = tried {
                imp.give_up(&why);
            }
        }
        !self.has_failed()
    }

    /// Whether nothing is shown until a restart.
    pub fn has_failed(&self) -> bool {
        matches!(*self.imp().verdict.borrow(), Verdict::Failed)
    }

    /// Begin the entrance with this character.
    pub fn show_avatar(&self, avatar: Avatar) {
        self.show_with(Some(avatar));
    }

    /// Begin the entrance with nobody on the logo.
    pub fn show_logo(&self) {
        self.show_with(None);
    }

    fn show_with(&self, avatar: Option<Avatar>) {
        let imp = self.imp();
        self.clear();
        if self.has_failed() {
            return;
        }
        imp.avatar.replace(avatar);
        imp.wanted.set(true);
        self.set_visible(true);
        imp.go();
    }

    /// Nothing over the flat logo.
    pub fn clear(&self) {
        let imp = self.imp();
        self.set_visible(false);
        imp.wanted.set(false);
        imp.avatar.take();
        imp.forget_renderer();
        imp.t.set(0.0);
    }

    /// Stand still while the bar is open.
    pub fn hold(&self, held: bool) {
        self.imp().held.set(held);
        self.imp().go();
    }

    /// The part of the page to show, from [`place`].
    pub fn set_region(&self, region: [f64; 4]) {
        if self.imp().region.replace(region) != region {
            self.queue_render();
        }
    }

    /// Whether this shows its logo or its character, so that the flat one must not be
    /// under it: the solid one moves.
    pub fn is_solid(&self) -> bool {
        let imp = self.imp();
        self.is_mapped() && matches!(*imp.verdict.borrow(), Verdict::Good { .. }) && imp.renderer.borrow().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With the logo where `Layout::at` puts it, for buttons of the usual width.
    fn placed(width: f64, height: f64) -> Option<(Rect, [f64; 4])> {
        let scale = (width / 1024.0).min(height / 754.0).clamp(0.7, 1.6);
        let side = if width < 600.0 { 24.0 } else { 64.0 };
        let x = (width - (1024.0 - LOGO[0]) * scale).max(side + 130.0 + 12.0 + 112.0 - 18.0);
        place([x.round(), (LOGO[1] * scale).round(), (LOGO[2] * scale).round()], width, height)
    }

    #[test]
    fn it_is_the_page_itself_at_the_designed_size() {
        let (at, region) = placed(1024.0, 754.0).unwrap();
        assert_eq!(at, (300.0, 0.0, 724.0, 754.0));
        assert_eq!(region, [300.0, 0.0, 724.0, 754.0]);
    }

    #[test]
    fn the_character_is_whole_and_not_stretched_at_any_size() {
        let mut shown = 0;
        for w in (320..2600).step_by(20) {
            for h in (300..1500).step_by(25) {
                let (w, h) = (f64::from(w), f64::from(h));
                let Some(((x, y, across, down), [left, top, width, height])) = placed(w, h) else { continue };
                shown += 1;
                assert!(x >= 0.0 && y == 0.0 && x + across == w && down == h, "{w}x{h}");
                assert!((across / width - down / height).abs() < 1e-9, "{w}x{h}");
                assert!(left + width >= 998.0 && top + height >= 728.0, "{w}x{h}");
                assert!(left <= LOGO[0] - MARGIN + 1e-9 || x == 0.0, "{w}x{h}");
            }
        }
        assert!(shown > 1000, "{shown}");
        // A small window, a very wide one, and two that would cut it off.
        for (w, h, whole) in
            [(820.0, 633.0, true), (2560.0, 754.0, true), (560.0, 754.0, false), (1024.0, 480.0, false)]
        {
            assert_eq!(placed(w, h).is_some(), whole, "{w}x{h}");
        }
    }

    #[test]
    fn right_to_left_it_stays_flat() {
        // The logo then begins outside the page.
        assert_eq!(place([1024.0 - 390.0 - 1080.0, 16.0, 1080.0], 1024.0, 754.0), None);
    }

    #[test]
    fn a_slow_driver_is_remembered_by_its_whole_name() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("cache/slow-3d-drivers");
        let (old, new) = ("Mesa Intel(R) HD 4000 (IVB GT2)", "Mesa Intel(R) HD 4000");
        assert!(!is_slow(old, &list));
        remember_slow(old, &list);
        remember_slow("another", &list);
        assert!(is_slow(old, &list) && is_slow("another", &list));
        assert!(!is_slow(new, &list));
        // By another Cordial.
        std::fs::write(&list, format!("0.0.0 {old}\n")).unwrap();
        assert!(!is_slow(old, &list));
        for software in ["llvmpipe (LLVM 21.1.6, 256 bits)", "softpipe", "SwiftShader Device"] {
            assert!(is_slow(software, &dir.path().join("none")), "{software}");
        }
    }

    #[test]
    fn a_driver_that_crashes_twice_in_a_row_is_not_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let marks = dir.path().join("cache/marks");
        let start = || Mark::new(marks.clone());
        let crash = || std::mem::forget(start());

        drop(start());
        assert!(!marks.exists(), "an ordinary end leaves nothing");
        crash();
        assert!(!has_crashed(&marks), "it may have been stopped by hand");
        // The driver could be looked at, and then crashed over the drawing.
        drop(start());
        crash();
        assert!(has_crashed(&marks));
        // By another Cordial.
        std::fs::write(&marks, "0.0.0\n0.0.0\n").unwrap();
        drop(start());
        crash();
        assert!(!has_crashed(&marks));
    }

    #[test]
    fn it_gives_up_when_it_is_slow_and_not_over_a_single_frame() {
        let after = |frames: &[(usize, u64)]| {
            let mut verdict = Verdict::default();
            let times = frames.iter().flat_map(|&(n, ms)| vec![Duration::from_millis(ms); n]);
            times.map(|took| verdict.take(took)).collect::<Result<Vec<_>, _>>().is_ok()
        };
        // The first two may take as long as they like.
        assert!(after(&[(2, 900), (10, 3)]));
        assert!(!after(&[(2, 3), (10, 13)]));
        // Slow for a while, and then for good.
        assert!(after(&[(12, 3), (5, 40), (1, 3), (5, 40)]));
        assert!(!after(&[(12, 3), (5, 40), (1, 3), (6, 40)]));
    }

    mod under {
        use super::*;

        /// What the page is to a [`View`]: for each time it was drawn, whether it
        /// left its own logo out.
        #[derive(Default)]
        pub struct Under {
            pub left_out: RefCell<Vec<bool>>,
        }

        #[glib::object_subclass]
        impl ObjectSubclass for Under {
            const NAME: &'static str = "CordialTestUnder";
            type Type = super::Under;
            type ParentType = gtk::Box;
        }

        impl ObjectImpl for Under {}
        impl BoxImpl for Under {}
        impl WidgetImpl for Under {
            fn snapshot(&self, snapshot: &gtk::Snapshot) {
                let view = self.obj().first_child().and_downcast::<View>().unwrap();
                self.left_out.borrow_mut().push(view.is_solid());
                self.parent_snapshot(snapshot);
            }
        }
    }

    glib::wrapper! {
        pub struct Under(ObjectSubclass<under::Under>)
            @extends gtk::Box, gtk::Widget,
            @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
    }

    #[test]
    #[ignore = "requires a GTK display and a graphics card; run alone"]
    fn the_flat_logo_is_back_after_a_late_failure() {
        gtk::init().unwrap();
        let view = View::new(Scene::Logo(crate::branding::current()), || false);
        view.set_hexpand(true);
        view.set_vexpand(true);
        view.set_region([300.0, 0.0, 724.0, 754.0]);
        let under: Under = glib::Object::new();
        under.append(&view);
        let window = gtk::Window::builder().default_width(724).default_height(754).child(&under).build();
        window.present();
        let until = |done: &dyn Fn() -> bool| {
            let started = Instant::now();
            while !done() {
                assert!(started.elapsed() < Duration::from_secs(10));
                glib::MainContext::default().iteration(false);
            }
        };
        // Somebody sat in the sleigh in the last start, and the driver crashed.
        std::mem::forget(Mark::new(marks(Scene::Sleigh)));
        let started = Instant::now();
        assert!(view.can_draw());
        println!("the driver was looked at in {:?}", started.elapsed());
        let left_out = || under.imp().left_out.borrow().last().copied();
        view.show_logo();
        until(&|| left_out() == Some(true));
        // The logo's good frames say nothing about that. After a second crash
        // neither view is tried.
        std::mem::forget(Mark::new(marks(Scene::Sleigh)));
        for scene in [Scene::Logo(crate::branding::current()), Scene::Sleigh] {
            assert!(!View::new(scene, || false).can_draw(), "{scene:?} is tried again");
        }
        view.clear();
        until(&|| left_out() == Some(false));
        let somebody = || read(&model::made_up::files(15)).unwrap();
        // Too slow at first, which is answered with a plainer character.
        view.imp().verdict.replace(Verdict::Timing(vec![Duration::from_secs(1); TRIED - 1]));
        view.show_avatar(somebody());
        until(&|| left_out() == Some(true));
        let is_plain = || !view.imp().renderer.borrow_mut().as_mut().unwrap().cheapen();
        assert!(is_plain(), "it was not made plainer");
        // Nor is the next one tried with the light that was too slow.
        view.show_avatar(somebody());
        until(&|| view.imp().renderer.borrow().is_some() && left_out() == Some(true));
        assert!(is_plain(), "the next character is not plainer");

        view.imp().give_up("a test");
        until(&|| left_out() == Some(false));
        assert!(!view.is_visible() && view.imp().renderer.borrow().is_none());
        // And it is not tried again.
        assert!(!view.can_draw());
        view.show_avatar(somebody());
        assert!(!view.is_visible());
    }
}
