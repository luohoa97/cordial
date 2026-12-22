//! The one window Cordial has: an `AdwWindow` carrying an `AdwToolbarView`, a
//! header bar and a content slot.
//!
//! [ADR-002](../../../docs/adr/ADR-002-core-shell-and-ui-handoff.md) gives core
//! a shell, and [ADR-011](../../../docs/adr/ADR-011-wayland-and-libadwaita.md)
//! makes it the same window as the engine's host: the shell fills the content
//! slot with the chooser, `cordial-runtime` with the engine's Wayland
//! subsurface.
//!
//! It stays deliberately thin. Settings, themes and plugin views belong to the
//! UI plugin, not here.

use gdk4_wayland::prelude::*;
use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;
use std::ffi::c_void;
use std::time::{Duration, Instant};

/// Whether GTK's built-in Inspector (`Ctrl+Shift+I` / `Ctrl+Shift+D`) should be
/// suppressed for Cordial windows, overridable via `CORDIAL_GTK_INSPECTOR=1`.
pub fn should_disable_gtk_inspector(allow_env: Option<&str>) -> bool {
    !allow_env.is_some_and(|v| !v.trim().is_empty() && v.trim() != "0")
}

/// Disable GTK's built-in interactive Inspector (`Ctrl+Shift+I` / `Ctrl+Shift+D`)
/// on `window` so gameplay/chat shortcuts cannot open a debugger overlay.
pub fn disable_gtk_inspector(window: &impl IsA<gtk::Window>) {
    static ALLOW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let allow = *ALLOW.get_or_init(|| {
        let env = std::env::var("CORDIAL_GTK_INSPECTOR").ok();
        !should_disable_gtk_inspector(env.as_deref())
    });
    if allow {
        return;
    }
    gtk::Window::set_interactive_debugging(false);
    window.connect_enable_debugging(|win, _| {
        // `GtkWindow::enable-debugging` is RUN_LAST without true-handled
        // accumulation, so returning `true` alone still lets GTK's default class
        // handler open `GtkInspectorWindow`; stop emission explicitly.
        glib::signal_stop_emission_by_name(win, "enable-debugging");
        gtk::Window::set_interactive_debugging(false);
        true
    });
}

/// The `xdg_toplevel` app_id this window carries, and X11's `WM_CLASS` before
/// it. Must keep matching `StartupWMClass` in
/// `packaging/io.github.luohoa97.Cordial.desktop` for the reasons in ADR-009 — GNOME
/// Shell, the screen-cast portal's window picker and every capture tool match a
/// window to its desktop entry through this string, and a drift shows up as a
/// missing icon rather than as an error. Pinned by
/// `tests::app_id_matches_the_desktop_entry`.
pub const APP_ID: &str = "Cordial";

/// The id WebKit and the desktop portals know this program by, which is not
/// [`APP_ID`] and must not be.
///
/// Without it `cordial-run`, which has no `GApplication`, gets a hashed name
/// from WebKit. Inside the Flatpak the portal then refuses the web process's
/// AT-SPI bus name, and opening any web window ends the client with `Invalid
/// sandbox a11y own name`.
///
/// A bare default `GApplication` supplies the id without touching the window:
/// the `xdg_toplevel` app_id still comes from the program name, `Cordial`
/// (ADR-009). It is never registered, because the shell owns this bus name.
const WEBKIT_APP_ID: &str = "io.github.luohoa97.Cordial";

/// Give WebKit an application id before anything asks it for one.
///
/// `applicationID()` is computed once per process, so this has to run before
/// the first `WebKitWebView` -- `init_wayland` is the latest that can be. The
/// application is leaked rather than stored: `g_application_set_default` holds
/// no reference, and the default silently reverts to none when it is finalised.
fn claim_webkit_application_id() {
    use libadwaita::gio;
    if gio::Application::default().is_some() {
        return;
    }
    let app =
        gio::Application::builder().application_id(WEBKIT_APP_ID).flags(gio::ApplicationFlags::NON_UNIQUE).build();
    app.set_default();
    std::mem::forget(app);
}

/// What the header bar says: the brand name and `version::full()`. Nothing
/// about graphics, which can change at run time (`CORDIAL_COUNT_GL=1` answers
/// that).
pub fn title() -> String {
    // The name rather than a literal, so the twice-a-year joke reaches the one
    // place a user actually reads it. See `branding`: decided once, never
    // polled, and never applied to anything in the repository.
    format!("{} {}", crate::branding::current().name(), crate::version::full())
}

/// Clamp a requested window size to something that fits on one monitor.
///
/// The arithmetic is `cordial_window_policy::fit_within`, shared with
/// Rosemary's host; the bug it exists for and its floors are documented there.
fn fit_within(requested: (i32, i32), monitor: (i32, i32)) -> (i32, i32) {
    cordial_window_policy::fit_within(requested, monitor)
}

/// The geometry of every monitor GDK currently lists.
fn monitor_geometries() -> Vec<(i32, i32)> {
    let Some(display) = gtk::gdk::Display::default() else {
        return Vec::new();
    };
    let monitors = display.monitors();
    (0..monitors.n_items())
        .filter_map(|i| monitors.item(i))
        .filter_map(|m| m.downcast::<gtk::gdk::Monitor>().ok())
        .map(|m| {
            let g = m.geometry();
            (g.width(), g.height())
        })
        .collect()
}

/// The smallest monitor attached, which is the only safe guess before the
/// window exists: Wayland does not say which output a toplevel will be mapped
/// on until after the fact, so the default size has to fit any of them.
///
/// Do not add a second `set_default_size` after mapping: `content_rect`, and so
/// the subsurface's position, pointer coordinates and IME rectangle, come from
/// this window's geometry. `docs/analysis/log-window-graphics.md` has the
/// measurement.
fn smallest_monitor() -> Option<(i32, i32)> {
    monitor_geometries().into_iter().min_by_key(|(w, h)| (*w as i64) * (*h as i64))
}

/// Bring GTK up for a process that is hosting the engine's Wayland surface.
///
/// The backend is forced to Wayland, since the engine's surface can only be a
/// subsurface of a Wayland surface.
///
/// **It takes both a call and an environment variable.** With
/// `gdk_set_allowed_backends("wayland")` alone and `GDK_BACKEND=x11` exported
/// (ordinary on GNOME sessions), GTK opens no display at all and fails with
/// only `Failed to initialize GTK`. The variable is overwritten only when set to
/// something else, because it is a process-global write with the engine's
/// threads already running.
///
/// `glib::set_prgname` because a window with no `GApplication` takes its
/// app_id from the program name ([`APP_ID`]); `claim_webkit_application_id` is
/// the WebKit half.
pub fn init_wayland() -> Result<(), String> {
    // See `adopt_user_locale_for_gtk`: GTK would otherwise put the user's
    // decimal separator back, with the engine already running.
    gtk::disable_setlocale();
    if std::env::var("GDK_BACKEND").is_ok_and(|v| v != "wayland") {
        // SAFETY: `g_setenv` is not thread-safe against a concurrent
        // `getenv`, which is why the standard library marks its equivalent
        // unsafe. This runs on the thread that is about to initialise GTK,
        // before any GTK or GDK call, and the engine's own threads do not read
        // this variable — nothing in `libroblox.so` has heard of GDK.
        unsafe { glib::setenv("GDK_BACKEND", "wayland", true) }
            .map_err(|e| format!("could not force GDK_BACKEND=wayland: {e}"))?;
    }
    gtk::gdk::set_allowed_backends("wayland");
    glib::set_prgname(Some(APP_ID));
    claim_webkit_application_id();
    adw::init().map_err(|e| format!("libadwaita would not initialise: {e}"))?;
    unmute_waylands_own_errors();
    Ok(())
}

/// Take the user's locale for text and translations, and nothing else.
///
/// `libroblox.so` expects bionic's C locale, and its number formatting resolves
/// to glibc. With a decimal comma the Home page's tiles overlapped (#122,
/// `docs/analysis/log-startup.md`).
///
/// Called once from `cordial-run`'s `main`, **before the engine has a thread**,
/// because `setlocale` is not thread-safe. The GTK entry points disable their
/// own `setlocale` for the same reason: they run later, and `LC_ALL` there
/// would override this.
///
/// Two categories by name, not `LC_ALL` with numbers put back: the engine also
/// imports `strftime`, so `LC_TIME` must stay C. `LC_CTYPE` and `LC_MESSAGES`
/// are what GTK's input methods and translations read.
pub fn adopt_user_locale_for_gtk() {
    // SAFETY: both strings are NUL-terminated literals, and per the doc above
    // this runs before any other thread exists.
    unsafe {
        libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
        libc::setlocale(libc::LC_MESSAGES, c"".as_ptr());
    }
}

/// Let libwayland's fatal messages reach the terminal again.
///
/// GTK4 logs them at `G_LOG_LEVEL_DEBUG`, which is dropped by default, so a
/// protocol error shows only `Error 71 (Protocol error)` before `_exit(1)`. A
/// `Gdk`-domain handler sees them whatever `G_MESSAGES_DEBUG` says, without the
/// rest of GDK's debug output (`docs/analysis/log-window-graphics.md`).
///
/// The substring test is deliberately small: a `wl_display.error`
/// (`<interface>#<id>: error <code>:`) and `has no event <n>` for an opcode
/// outside one of `cordial_runtime::android::wayland`'s hand-written tables.
/// Missing a third shape costs a diagnostic only.
fn unmute_waylands_own_errors() {
    glib::log_set_handler(Some("Gdk"), glib::LogLevels::LEVEL_DEBUG, false, false, |_domain, _level, message| {
        if message.contains(": error ") || message.contains("has no event") {
            tracing::warn!(target: "wayland", "{message}");
        }
    });
}

/// A built, not-yet-presented shell window.
///
/// Holds GTK objects, which are `Rc`-refcounted and must only ever be touched
/// from the thread that ran [`init_wayland`]. Nothing in this type is
/// `Send`/`Sync` and it must not be made so; the runtime keeps its copy behind
/// a wrapper whose own comment names the same rule.
pub struct HostWindow {
    /// An `adw::Window` when Cordial draws the bar, a plain `gtk::Window` when
    /// the compositor does -- see [`compositor_draws_the_bar`].
    window: gtk::Window,
    /// Whether the compositor draws this window's title bar (ADR-074).
    server_side: bool,
    /// ADR-056's strip. See [`install_visibility_anchor`].
    anchor: gtk::Box,
    header: adw::HeaderBar,
    toolbar: adw::ToolbarView,
    /// The widget the content occupies. Its allocation — not the window's — is
    /// what the engine's subsurface is sized and positioned from, so that the
    /// header bar's height never has to be assumed anywhere.
    content: gtk::Widget,
    text_layer: gtk::Fixed,
    /// The line [`Self::show_note`] has up, if any.
    note: std::rc::Rc<std::cell::RefCell<Option<gtk::Popover>>>,
    /// The editor itself: a real editable GTK widget, not a picture of one.
    ///
    /// It was a `GtkLabel` mirroring a buffer Cordial owned, with a caret
    /// Cordial drew. That worked and was miserable to use -- no selection, no
    /// click-to-position, no double-click-to-word, a caret that did not blink,
    /// and every one of those would have had to be written by hand. Reported as
    /// "the text field is so weird ... our own handling is ultra awkward".
    ///
    /// A `gtk::Text` is the bare editable widget behind `GtkEntry`, without the
    /// frame and background an entry draws, which is what suits sitting
    /// invisibly on top of a box Roblox has already drawn.
    editor: gtk::Text,
    /// Font size and colours for the current box. Reloaded when a box takes
    /// focus rather than styled per keystroke -- see [`HostWindow::set_text_overlay`].
    editor_css: gtk::CssProvider,
    /// The title-bar preference in force. A cell because it changes while the
    /// window is up (ADR-044), and shared because the fullscreen handler reads
    /// it each time the window enters or leaves fullscreen and must see the
    /// current choice, not the one the window was built with.
    title_bar: std::rc::Rc<std::cell::Cell<crate::title_bar::TitleBar>>,
    /// Holds [`COMPACT_SHEET`] when the bar is compact and nothing otherwise.
    compact_css: gtk::CssProvider,
    /// Where the editor is in surface coordinates, so the input-region punch
    /// can hand that one rectangle back to GTK. `None` when nothing is focused.
    editor_rect: std::cell::Cell<Option<(i32, i32, i32, i32)>>,
    /// Set while Cordial is seeding the widget from the engine's text, so the
    /// change signal does not echo Cordial's own write straight back at it.
    editor_seeding: std::rc::Rc<std::cell::Cell<bool>>,
    /// What to tell when the user edits. Installed by the runtime, which owns
    /// the push to `syncTextboxTextAndCursorPosition2`.
    editor_changed: std::rc::Rc<std::cell::RefCell<Option<Box<dyn Fn(&str, i32)>>>>,
    /// Called when Enter is pressed in the single-line editor, GTK's
    /// `activate`. Absent on the multi-line one on purpose: Enter there is a
    /// newline in the text, not an action. See [`Self::connect_editor_activate`].
    editor_activated: std::rc::Rc<std::cell::RefCell<Option<Box<dyn Fn()>>>>,
    /// The font family the engine draws with, once the runtime has found it in
    /// the APK. `None` until then, and `None` for ever if it is not there --
    /// see [`HostWindow::set_editor_font_family`].
    editor_font_family: std::cell::RefCell<Option<String>>,
    /// The multi-line editor for a Roblox `TextBox` with `MultiLine` true.
    ///
    /// `gtk::Text` cannot hold more than one line -- see [`Self::editor`]'s own
    /// doc -- so a genuinely multi-line box (Circuit Maker 2's assembler and
    /// ROM boxes, a code editor, a chat entry more than one line tall) needs a
    /// widget that can wrap and scroll. `gtk::TextView` is GTK's editable
    /// multi-line widget; [`Self::editor_multiline_scroll`] is the
    /// `gtk::ScrolledWindow` that actually sits in [`Self::text_layer`], so
    /// text past the box's height scrolls inside the box instead of spilling
    /// onto the canvas. Exactly one of `editor`/`editor_multiline` is visible
    /// at a time -- chosen in [`Self::set_text_overlay`] by
    /// `TextOverlay::multiline` -- and [`Self::editor_active_multiline`]
    /// records which, for devctl's `paste`/`settext` to route to.
    editor_multiline: gtk::TextView,
    /// The scrollable container [`Self::editor_multiline`] sits in, and the
    /// widget [`Self::text_layer`] actually places and sizes. See
    /// [`Self::editor_multiline`].
    editor_multiline_scroll: gtk::ScrolledWindow,
    /// Same purpose as [`Self::editor_seeding`], and kept separate rather than
    /// shared: the two widgets' change signals fire independently of each
    /// other and only one editor is ever live, but a single flag toggled by
    /// both would race if a stray signal from the widget being hidden arrived
    /// after the other had already started seeding.
    editor_multiline_seeding: std::rc::Rc<std::cell::Cell<bool>>,
    /// The one `GtkTextTag` carrying the current box's font family, weight,
    /// style and size, reapplied across the whole buffer on every change.
    ///
    /// `gtk::TextView` has no per-widget equivalent of `gtk::Text::set_attributes`
    /// -- a `GtkTextBuffer`'s formatting lives in tags attached to ranges of
    /// text, not in one Pango attribute list for the whole widget. One mutable
    /// tag, restyled here and kept applied to the entire buffer (see the
    /// `connect_changed` handler installed in [`Self::new`]), gets the same
    /// effect as `gtk::Text`'s attribute list without hand-tracking which
    /// ranges are tagged.
    editor_multiline_tag: gtk::TextTag,
    /// Which of `editor`/`editor_multiline` [`Self::set_text_overlay`] last
    /// showed. `false` (and no editor visible) once a box has blurred.
    editor_active_multiline: std::cell::Cell<bool>,
    /// Whether the canvas is currently lowered. Remembered for the CSS class;
    /// the input region no longer depends on it, see [`HostWindow::set_canvas_cutout`].
    canvas_see_through: std::cell::Cell<bool>,
    /// So the "no window size" line is printed once per episode rather than
    /// every pump. See [`HostWindow::refresh_opaque_region`].
    opaque_unsized: std::cell::Cell<bool>,
    /// Window and surface sizes the regions were last written for, so a resize
    /// that leaves the canvas alone still rewrites them. See
    /// [`cordial_window_policy::region_sizes_changed`].
    region_sizes: std::cell::Cell<Option<cordial_window_policy::RegionSizes>>,
    /// When the sizes above last changed, until the regions are rewritten once
    /// more after it has gone quiet.
    resized_at: std::cell::Cell<Option<Instant>>,
    /// The canvas rectangle in surface coordinates, as last given to
    /// [`HostWindow::set_canvas_cutout`]. Remembered so the input region can be
    /// rebuilt when the *editor* moves, without waiting for the next geometry
    /// sync to supply the canvas again.
    canvas_rect: std::cell::Cell<Option<(i32, i32, i32, i32)>>,
    last_cutout: std::cell::Cell<Option<CutoutKey>>,
    /// Whether a web-view dialog is up, so [`input_region`] stops punching the
    /// canvas out of what GTK will accept clicks for.
    ///
    /// Separate from `canvas_see_through`, which both the editor and a dialog
    /// set: those two want opposite answers here. See `input_region`.
    dialog_up: std::cell::Cell<bool>,
    canvas_in_input_region: std::cell::Cell<bool>,
    /// The frame clock's counter when a lowering was last prepared, and whether
    /// `after-paint` has fired since. `None` when no lowering is being
    /// prepared. See [`HostWindow::arm_present_probe`].
    present_probe: std::cell::RefCell<Option<PresentProbe>>,
}

/// Geometry and surface key cached by [`HostWindow::set_canvas_cutout`] so
/// identical per-tick syncs do not rebuild the opaque region. The input region
/// is deliberately not covered by it; see that function.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CutoutKey {
    canvas: (i32, i32, i32, i32),
    surface: (i32, i32),
    window: (i32, i32),
    transform: (u64, u64),
}

/// What [`HostWindow::arm_present_probe`] remembers between ticks.
struct PresentProbe {
    /// The last frame that had begun when the probe was armed. Any frame with a
    /// higher counter was laid out after the window was made transparent, so it
    /// carries the new background.
    counter: i64,
    /// Set by the frame clock's `after-paint`. Weaker than a presentation
    /// report -- see [`HostWindow::present_probe_committed`] -- and only the
    /// answer when the compositor cannot report presentation at all.
    painted: std::rc::Rc<std::cell::Cell<bool>>,
    handler: glib::SignalHandlerId,
}

/// The Android editor rectangle Roblox asks the platform to paint over its
/// surface while a TextBox has focus.
pub struct TextOverlay<'a> {
    pub text: &'a str,
    pub caret_chars: i32,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    /// Device pixels, the same units as `x`/`y`/`width`/`height` -- but unlike
    /// those, this is not necessarily the engine's own number verbatim. The
    /// runtime multiplies it by the resolved font's `fromRbxFontRatio` before
    /// it reaches here, when a per-box font was resolved; see
    /// `android::editor_font`'s note on that field for why.
    pub font_size: f32,
    pub text_color: u32,
    pub password: bool,
    /// The family this particular box is drawn in, when the runtime managed to
    /// resolve one out of the APK's own font table.
    ///
    /// Per box rather than per process because a game restyles individual
    /// TextBoxes: the login form and an in-experience chat entry are different
    /// fonts in the same session. `None` falls back to the process-wide family
    /// [`HostWindow::set_editor_font_family`] installed, which is Roblox's UI
    /// font and right for everything the game did not touch.
    pub font_family: Option<&'a str>,
    /// OpenType/CSS weight -- 400 regular, 700 bold -- meaningful only when
    /// `font_family` is `Some`. Roblox's own UI uses four weights of one
    /// family, so a family without a weight collapses Medium, Bold and
    /// ExtraBold into Regular.
    pub font_weight: i32,
    pub font_italic: bool,
    /// True when the engine gave no geometry and Cordial placed the editor
    /// itself. Such an editor is not sitting on the box, so it has to carry its
    /// own chrome to be legible -- see the CSS class below.
    pub fallback: bool,
    /// Roblox's `Enum.TextXAlignment`: `Left` = 0, `Right` = 1, `Center` = 2.
    /// These are Roblox's own published scripting-API ordinals -- not
    /// something read out of a binary -- and they line up with what
    /// `native/android_classes.cpp`'s `CordialTextBoxInfo::x_alignment`
    /// carries. See [`gtk_xalign`] for where they turn into a GTK property,
    /// and that function's own doc for why this is `Right`/`Center` and not
    /// the `Center`/`Right` this project assumed before 2026-09-26.
    pub x_alignment: i32,
    /// Roblox's `Enum.TextYAlignment`: `Top` = 0, `Center` = 1, `Bottom` = 2.
    /// See [`vertical_placement`] -- `gtk::Text` has no equivalent property of
    /// its own, so this is applied by resizing the widget rather than by
    /// setting an attribute.
    pub y_alignment: i32,
    /// Roblox's `TextBox.MultiLine`, from constructor slot 5.
    ///
    /// **As of the `gtk::TextView` overlay, this picks the widget.** `true`
    /// places [`HostWindow::editor_multiline`] -- a real multi-line, scrolling
    /// editor -- instead of the single-line [`HostWindow::editor`]. Before
    /// that widget existed this field was only ever *reported*: every box got
    /// the single-line `gtk::Text` and [`vertical_placement`] special-cased a
    /// `true` here to leave the box's full rectangle alone rather than
    /// shrinking it to one line, which was the wrong failure mode for a box
    /// nothing could yet fill properly. `vertical_placement` no longer takes this at all, because a
    /// box this is true for never reaches it any more.
    pub multiline: bool,
    /// Roblox's `TextBox.TextWrapped`, constructor slot 13.
    ///
    /// Only consulted by the multi-line editor -- `gtk::Text` never wraps,
    /// being one line by definition, so a single-line box's own wrapping
    /// preference has nothing to apply to here.
    pub text_wrapped: bool,
}

/// GTK's `Editable::set_alignment` fraction for Roblox's `xAlignment`.
///
/// **The ordinals are `Left=0, Right=1, Center=2`**, not alphabetical: checked
/// against Roblox's published `TextXAlignment` reference
/// (`create.roblox.com/docs/reference/engine/enums/TextXAlignment`). That the
/// value arrives in this slot comes from the argument order of mocktail's
/// `NativeTextBoxInfo` constructor (`src/jnivm/jnivm.cc`, Apache-2.0).
fn gtk_xalign(x_alignment: i32) -> f32 {
    match x_alignment {
        1 => 1.0,
        2 => 0.5,
        // `0` (Left) and anything this build has never seen: Roblox's own
        // default, and the one value this project has actually observed.
        _ => 0.0,
    }
}

/// [`gtk_xalign`]'s counterpart for [`HostWindow::editor_multiline`]:
/// `gtk::TextView` has no `Editable::set_alignment`, only
/// `set_justification`, so the three points need a second mapping onto a
/// different enum rather than a fraction. Same ordinals, same 2026-09-26
/// correction, same reasoning -- see that function's doc comment -- kept as
/// its own named function rather than inlined at the one call site so a
/// future edit to one mapping cannot silently leave the other on the old
/// ordinals, which is exactly how the multi-line branch would otherwise have
/// kept drawing `Right` centred and `Center` flush right after the
/// single-line fix.
fn gtk_justification(x_alignment: i32) -> gtk::Justification {
    match x_alignment {
        1 => gtk::Justification::Right,
        2 => gtk::Justification::Center,
        _ => gtk::Justification::Left,
    }
}

/// The rectangle an opaque region should cover, or `None` when the window has
/// no usable size.
///
/// Pure and separate from [`HostWindow::refresh_opaque_region`] so it can be
/// tested without a compositor.
///
/// The window rather than the surface, because a GTK surface carries the
/// client-side decoration shadow, and an opaque shadow drags a stale halo and
/// loses the rounded corners.
fn opaque_bounds(
    window_w: i32,
    window_h: i32,
    _surface_w: i32,
    _surface_h: i32,
    dx: f64,
    dy: f64,
) -> Option<(i32, i32, i32, i32)> {
    if window_w <= 0 || window_h <= 0 {
        return None;
    }
    Some((dx.round() as i32, dy.round() as i32, window_w, window_h))
}

/// The overlap of two `(x, y, w, h)` rectangles, zero-sized when disjoint.
fn intersect_rects(a: (i32, i32, i32, i32), b: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    let x = a.0.max(b.0);
    let y = a.1.max(b.1);
    let right = (a.0 + a.2).min(b.0 + b.2);
    let bottom = (a.1 + a.3).min(b.1 + b.3);
    (x, y, (right - x).max(0), (bottom - y).max(0))
}

/// How long the window's size must stay put before its regions are rewritten
/// a final time.
const RESIZE_SETTLE: Duration = Duration::from_millis(300);

/// How far in from each edge the window's own corners are rounded.
///
/// libadwaita's `$window_radius`. It is a constant here because GTK exposes no
/// way to read a CSS corner radius back, and it does not need to be exact --
/// **the error is only safe in one direction.** Insetting further than the real
/// radius costs a few pixels of blending the compositor would otherwise have
/// skipped. Insetting less leaves black corners, which is the whole bug. If a
/// theme ever rounds a window harder than this, raise it.
const WINDOW_CORNER_RADIUS: i32 = 12;

/// The opaque region's rectangles, with the rounded corners left out.
///
/// One rectangle over a rounded window paints its corners black: GTK draws
/// nothing outside the radius, and the compositor has been told not to blend
/// there. Two overlapping bands, one inset each way, cover everything but the
/// corner squares.
///
/// A window too small to inset claims nothing, as [`opaque_bounds`] does for
/// one with no size.
fn corner_safe_rects(x: i32, y: i32, w: i32, h: i32, radius: i32) -> Vec<(i32, i32, i32, i32)> {
    if radius <= 0 {
        return vec![(x, y, w, h)];
    }
    if w <= radius * 2 || h <= radius * 2 {
        return Vec::new();
    }
    vec![(x + radius, y, w - radius * 2, h), (x, y + radius, w, h - radius * 2)]
}

/// Where to place the single-line `gtk::Text` overlay vertically, given
/// Roblox's `yAlignment`, as `(y, height)`.
///
/// `gtk::Text` has no vertical alignment and centres its line in whatever
/// height it gets, so `Center` needs nothing. `Top` and `Bottom` shrink the
/// widget to its natural line height (from `gtk::Widget::measure`, after the
/// font is set) and anchor it at that edge; both are **`UNVERIFIED`** on a live
/// box. A multi-line box uses [`HostWindow::editor_multiline`] instead.
/// [`vertical_placement_tests`] covers the arithmetic.
fn vertical_placement(y_alignment: i32, box_y: i32, box_h: i32, natural_h: i32) -> (i32, i32) {
    let h = natural_h.clamp(1, box_h.max(1));
    match y_alignment {
        0 => (box_y, h),
        2 => (box_y + (box_h - h).max(0), h),
        // `1` (Centre), and anything this build has never seen: unchanged
        // from before this function existed.
        _ => (box_y, box_h),
    }
}

/// Where to place the multi-line `gtk::TextView` overlay vertically: the
/// box's own rectangle, always.
///
/// A separate function from [`vertical_placement`] rather than a shared one
/// with a flag, because there is nothing left to share -- a multi-line box
/// has no single line to anchor a `Top`/`Bottom` alignment against, so
/// `yAlignment` is not consulted at all. Kept as a named, tested function
/// anyway rather than inlined at the one call site, so the choice is visible
/// next to [`vertical_placement`]'s and a future edit cannot silently drop the
/// "always the whole box" guarantee the way the old shared function nearly
/// did for the single-line widget.
fn multiline_placement(box_y: i32, box_h: i32) -> (i32, i32) {
    (box_y, box_h)
}

/// The stylesheet that gives the focused box's colour to both editors.
///
/// **A `GtkTextView` takes its text colour from its own node, not from the
/// `text` child inside it**, and the rule used to name only the child. The
/// single-line editor drew in the engine's colour and the multi-line one in the
/// theme's: white under a dark theme, near-black under a light one. A light
/// theme over a dark game is black text on black, in a box that holds every
/// character typed into it -- the shape of #86 ("the text I type doesn't show
/// up, but it's still there"). Measured on a nested sway with a photograph of
/// the output (`tools/text-input-e2e.py --visibility`): typing 12 characters
/// added 56 pixels of the engine's #d5d5dd to the single-line editor and none
/// to the multi-line one, in both themes, and the multi-line text came out
/// near-black under the light one.
fn editor_colour_sheet(rgb: &str) -> String {
    format!(
        ".cordial-editor, .cordial-editor-multiline, .cordial-editor-multiline text \
         {{ color: {rgb}; caret-color: {rgb}; }}"
    )
}

/// Pango's `Weight` from an OpenType weight number.
///
/// A match rather than `Weight::__Unknown`, which is `doc(hidden)` and would be
/// reaching behind the binding. The ladder is Pango's own constants, and the
/// nearest-below rule means a font declaring some off-ladder weight still asks
/// for the closest thing Pango has a name for instead of silently becoming
/// Normal.
fn pango_weight(open_type: i32) -> gtk::pango::Weight {
    use gtk::pango::Weight;
    match open_type {
        ..=149 => Weight::Thin,
        150..=249 => Weight::Ultralight,
        250..=324 => Weight::Light,
        325..=364 => Weight::Semilight,
        365..=389 => Weight::Book,
        390..=449 => Weight::Normal,
        450..=549 => Weight::Medium,
        550..=649 => Weight::Semibold,
        650..=749 => Weight::Bold,
        750..=849 => Weight::Ultrabold,
        850..=949 => Weight::Heavy,
        _ => Weight::Ultraheavy,
    }
}

/// The cursor to show over the engine's canvas, and over the editor drawn on
/// top of it.
///
/// `None` in GTK's sense means "inherit", which is not what is wanted -- the
/// window's own cursor would show through. `"none"` is the CSS cursor keyword
/// for *draw nothing*, which is what a surface Roblox is drawing its own
/// pointer into needs.
///
/// `CORDIAL_SHOW_CURSOR=1` restores the host cursor, which is the debugging
/// switch this has always had; it now works by not overriding the widget
/// rather than by skipping a Wayland request, and so covers the editor too.
fn canvas_cursor() -> Option<&'static str> {
    if std::env::var_os("CORDIAL_SHOW_CURSOR").is_some() {
        None
    } else {
        Some("none")
    }
}

/// The sheet that makes the header bar compact, loaded into its own provider so
/// the preference can change while the window is up (ADR-044): clearing a
/// provider is one call, where removing rules from the middle of the main sheet
/// would mean parsing all of it again.
///
/// 30 px: a 24 px button with 3 px on every side, which also centres it in the
/// window's rounded corner. It was 40 until 0.36.2, whatever `min-height` said,
/// because libadwaita pads the box inside `windowhandle` by 6 px and the sheet
/// never touched that. Not smaller: under about 30 the controls are cut off or
/// crowd the edge. A bar this size was once everybody's and was put back
/// (f3431d2); it is a choice now, and Default is still the platform's.
const COMPACT_SHEET: &str = " .cordial-engine-host headerbar { min-height: 30px; } \
                 .cordial-engine-host headerbar windowhandle > box { padding: 3px; } \
                 .cordial-engine-host headerbar windowcontrols button { \
                     min-width: 24px; min-height: 24px; padding: 0; margin: 0; \
                 }";

impl HostWindow {
    /// Build the window with an empty canvas in the content slot.
    ///
    /// `width`/`height` are the *content* size the caller wants; the header bar
    /// is added on top of that, so the engine gets the resolution it asked for
    /// rather than that minus a titlebar.
    pub fn with_canvas(title: &str, width: i32, height: i32) -> Self {
        let title_bar = crate::title_bar::TitleBar::from_env();
        // With no header bar the window carries the visibility anchor instead,
        // so the content still comes out the size the caller asked for.
        // Not when it starts Hidden: with no bar to draw, all a plain window
        // would do is lose the resize edges an `adw::Window` brings along.
        let server_side = title_bar != crate::title_bar::TitleBar::Hidden && compositor_draws_the_bar();
        let chrome_height = if reveals_own_bar(server_side, title_bar, false) {
            header_height_hint()
        } else {
            anchor_height(kwin_shows_its_bar(server_side, title_bar.revealed(false), false))
        };
        // A `GtkDrawingArea` with no draw function paints nothing at all, so
        // what shows through is the themed window background — which is
        // exactly what ADR-011 asks for behind the canvas ("the desktop's own
        // background colour, following light and dark mode, rather than a
        // flash of white"), with no CSS of Cordial's own involved.
        let canvas = gtk::DrawingArea::new();
        canvas.set_hexpand(true);
        canvas.set_vexpand(true);
        // **This does nothing over the engine, and is set anyway.**
        //
        // Over the canvas the compositor gives pointer focus to the engine's
        // subsurface, not to this widget: `refresh_input_region` punches the
        // canvas rectangle out of the parent's input region on purpose, so GDK
        // never sees the pointer there and never consults a widget cursor.
        // `wayland::pointer::pointer_enter`'s `hide_pointer` is what actually hides it,
        // and removing that on the belief that this replaced it put the system
        // cursor straight back -- "I still see the system cursor".
        //
        // Kept because it costs nothing and is right for the moments GDK *does*
        // own the pointer over this widget: before the engine's subsurface
        // exists at all, and any future arrangement that stops punching the
        // hole. What it must not do is imply the line below is load-bearing.
        canvas.set_cursor_from_name(canvas_cursor());
        let host = Self::build(title, width, height + chrome_height, &canvas, server_side);
        host.toolbar.set_reveal_top_bars(reveals_own_bar(server_side, title_bar, false));
        host.window.set_decorated(!server_side || title_bar.revealed(false));
        host.title_bar.set(title_bar);
        if server_side {
            let anchor = host.anchor.clone();
            let place = move |w: &gtk::Window| {
                anchor.set_visible(anchor_height(kwin_shows_its_bar(true, w.is_decorated(), w.is_fullscreen())) > 0);
            };
            place(&host.window);
            host.window.connect_decorated_notify(place.clone());
            host.window.connect_fullscreened_notify(place);
        }
        // A bar the compositor draws has an icon in it. `APP_ID` is not the
        // desktop file's name, so KWin found none and drew the Wayland logo.
        host.window.set_icon_name(Some(crate::branding::current().icon()));

        // Hide the header bar while fullscreen. Restore it afterwards only
        // when the saved preference has not hidden windowed chrome too.
        //
        // GTK does not do this for you and is right not to: it cannot know
        // whether a given toolbar is chrome the user wants gone or part of the
        // application. For a game it is chrome. Without this, fullscreening
        // leaves the title bar sitting across the top of the picture, which is
        // what "fullscreen still shows the titlebar" means and is not a
        // compositor problem — the window really is fullscreen, the bar is
        // simply still inside it.
        //
        // `set_reveal_top_bars` rather than hiding the header directly, because
        // ToolbarView owns the space it occupies: hiding the child leaves the
        // gap it was sitting in.
        {
            let toolbar_for_fs = host.toolbar.clone();
            let choice = host.title_bar.clone();
            host.window.connect_fullscreened_notify(move |w| {
                toolbar_for_fs.set_reveal_top_bars(reveals_own_bar(server_side, choice.get(), w.is_fullscreen()));
                // Leaving fullscreen left the bar missing until the app menu
                // was opened and closed. The reveal alone need not reach the
                // compositor: GSK can judge a fullscreen-transition frame
                // undamaged and skip the commit, the same failure f56e466 hit
                // for the canvas. Queue a redraw from idle, once the notify has
                // returned, so the revealed bar is actually presented.
                let w = w.clone();
                glib::idle_add_local_once(move || w.queue_draw());
            });
        }
        host.window.add_css_class("cordial-engine-host");
        // **The window itself is not transparent, and must not be.** A transparent
        // toplevel is only safe while the engine's subsurface is painting and stacked
        // above it, and otherwise is a window nobody can see or find. Only the drawing
        // area is transparent by default; the see-through class is added just while
        // the engine is deliberately lowered, when it is what paints the canvas.
        //
        // The header bar takes the desktop's colours. Its compact sizing is opt-in
        // from the Appearance page.
        let sheet = String::from(
            ".cordial-engine-host drawingarea { background-color: transparent; } \
             .cordial-engine-host .cordial-visibility-anchor { \
                 background-color: #000000; \
                 min-height: 1px; \
             } \
             .cordial-engine-host headerbar { \
                 background-color: @headerbar_bg_color; \
                 color: @headerbar_fg_color; \
                 background-image: none; \
             } \
             .cordial-engine-host.cordial-canvas-below, \
             .cordial-engine-host.cordial-canvas-below toolbarview, \
             .cordial-engine-host.cordial-canvas-below overlay { \
                 background-color: transparent; \
                 background-image: none; \
             } \
             .cordial-editor { \
                 background: none; \
                 background-image: none; \
                 border: none; \
                 box-shadow: none; \
                 outline: none; \
                 padding: 0; \
                 margin: 0; \
                 min-height: 0; \
                 min-width: 0; \
             } \
             .cordial-editor-multiline, .cordial-editor-multiline text { \
                 background: none; \
                 background-image: none; \
                 border: none; \
                 box-shadow: none; \
                 outline: none; \
                 padding: 0; \
                 margin: 0; \
                 min-height: 0; \
                 min-width: 0; \
             } \
             .cordial-editor-multiline-scroll { \
                 background: none; \
                 background-image: none; \
                 border: none; \
                 box-shadow: none; \
             } \
             popover.cordial-note > contents { \
                 border-radius: 22px; \
                 padding: 11px 22px; \
             } \
             .cordial-text-fallback { \
                 background-color: rgba(28, 28, 30, 0.94); \
                 color: #ffffff; \
                 border: 1px solid rgba(255, 255, 255, 0.25); \
                 border-radius: 8px; \
                 padding: 6px 10px; \
             }",
        );
        let css = gtk::CssProvider::new();
        css.load_from_string(&sheet);
        gtk::style_context_add_provider_for_display(
            &WidgetExt::display(&host.window),
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        // After the main sheet at the same priority, so where both name the same
        // property this one wins, as it did when it was appended to it.
        host.compact_css.load_from_string(if title_bar == crate::title_bar::TitleBar::Compact {
            COMPACT_SHEET
        } else {
            ""
        });
        gtk::style_context_add_provider_for_display(
            &WidgetExt::display(&host.window),
            &host.compact_css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
        // The editor's own sheet, empty until a box takes focus and reloaded
        // with that box's font size and colours each time one does. Separate
        // from the sheet above because that one is written once and this one is
        // rewritten, and reparsing the whole stylesheet to restyle one widget
        // would restyle the header bar too.
        gtk::style_context_add_provider_for_display(
            &WidgetExt::display(&host.window),
            &host.editor_css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1,
        );
        host
    }

    /// A window with Cordial's own header bar, which is what the launcher is:
    /// its bar holds the profile, menu and update buttons.
    pub fn new(title: &str, width: i32, height: i32, content: &impl IsA<gtk::Widget>) -> Self {
        Self::build(title, width, height, content, false)
    }

    fn build(title: &str, width: i32, height: i32, content: &impl IsA<gtk::Widget>, server_side: bool) -> Self {
        let header = adw::HeaderBar::new();
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        let anchor = install_visibility_anchor(&toolbar);
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(content));
        // A popover has to be taken off its parent before that goes, or GTK
        // complains about a widget finalised with a child left in it.
        let note: std::rc::Rc<std::cell::RefCell<Option<gtk::Popover>>> = Default::default();
        let left = note.clone();
        content.as_ref().connect_destroy(move |_| {
            if let Some(note) = left.borrow_mut().take() {
                note.unparent();
            }
        });
        let text_layer = gtk::Fixed::new();
        // **Off unless an editor is up, and this is not a tidiness setting.**
        // A `GtkFixed` is picked over its whole allocation, so a targetable one
        // spanning the content would swallow every pointer event GTK receives.
        // It is switched on for exactly as long as there is something in it to
        // click, which is also exactly as long as the input region has a hole
        // punched for that something.
        text_layer.set_can_target(false);
        text_layer.set_hexpand(true);
        text_layer.set_vexpand(true);

        let editor = gtk::Text::new();
        editor.set_visible(false);
        editor.add_css_class("cordial-editor");
        // The engine has already drawn the box; the editor supplies the text
        // and the caret and nothing else. `gtk::Text` is the bare widget from
        // inside a `GtkEntry` and draws no frame of its own -- there is
        // deliberately no `set_has_frame` here, and reaching for one resolves
        // to `ButtonExt`'s and fails to compile, which is a confusing way to
        // be told the widget was already the right choice. The background and
        // padding an entry would draw are turned off in CSS instead.
        editor.set_overflow(gtk::Overflow::Hidden);
        // **No pointer over a focused box.** Roblox draws its own cursor into the
        // frame, and the editor's rectangle is unioned into the parent's input region,
        // so GDK owns the pointer there and would otherwise show a system cursor.
        // `canvas_cursor` is `none`.
        editor.set_cursor_from_name(canvas_cursor());

        let editor_css = gtk::CssProvider::new();
        let editor_seeding = std::rc::Rc::new(std::cell::Cell::new(false));
        let editor_changed: std::rc::Rc<std::cell::RefCell<Option<Box<dyn Fn(&str, i32)>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let editor_activated: std::rc::Rc<std::cell::RefCell<Option<Box<dyn Fn()>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        {
            let sink = editor_activated.clone();
            editor.connect_activate(move |_| {
                if let Some(cb) = sink.borrow().as_ref() {
                    cb();
                }
            });
        }
        {
            // One closure behind an `Rc`, shared by both signals: the text and
            // the caret are one fact as far as the engine is concerned --
            // `syncTextboxTextAndCursorPosition2` takes them together -- and
            // reporting them from two independent handlers would send the
            // engine a caret for text it had not been told about yet.
            let seeding = editor_seeding.clone();
            let sink = editor_changed.clone();
            let widget = editor.clone();
            let notify: std::rc::Rc<dyn Fn()> = std::rc::Rc::new(move || {
                if seeding.get() {
                    return;
                }
                if let Some(cb) = sink.borrow().as_ref() {
                    cb(widget.text().as_str(), widget.position());
                }
            });
            let on_text = notify.clone();
            editor.connect_changed(move |_| on_text());
            editor.connect_notify_local(Some("cursor-position"), move |_, _| notify());
        }
        text_layer.put(&editor, 0.0, 0.0);

        // The multi-line editor. Same cursor and CSS reasoning as `editor`
        // above -- see its comments, not repeated here -- applied to a
        // `gtk::TextView` inside a `gtk::ScrolledWindow` instead of a bare
        // `gtk::Text`, because a `TextBox` with `MultiLine` true needs a
        // widget that can hold more than one line and scroll. See
        // [`HostWindow::editor_multiline`]'s own doc.
        let editor_multiline = gtk::TextView::new();
        editor_multiline.add_css_class("cordial-editor-multiline");
        editor_multiline.set_overflow(gtk::Overflow::Hidden);
        editor_multiline.set_cursor_from_name(canvas_cursor());
        let editor_multiline_scroll = gtk::ScrolledWindow::new();
        editor_multiline_scroll.set_child(Some(&editor_multiline));
        editor_multiline_scroll.set_has_frame(false);
        editor_multiline_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        editor_multiline_scroll.add_css_class("cordial-editor-multiline-scroll");
        editor_multiline_scroll.set_visible(false);

        // One tag, mutated in place rather than replaced, carries the current
        // box's font -- see [`HostWindow::editor_multiline_tag`]'s doc for why
        // `gtk::TextView` needs this where `gtk::Text` needed only an
        // attribute list.
        let editor_multiline_tag = gtk::TextTag::new(Some("cordial-editor-style"));
        let multiline_buffer = editor_multiline.buffer();
        multiline_buffer.tag_table().add(&editor_multiline_tag);

        let editor_multiline_seeding = std::rc::Rc::new(std::cell::Cell::new(false));
        {
            // Same shape as `editor`'s notify closure above: text and caret
            // are one fact to the engine, so both signals feed one sink.
            let seeding = editor_multiline_seeding.clone();
            let sink = editor_changed.clone();
            let buf = multiline_buffer.clone();
            let notify: std::rc::Rc<dyn Fn()> = std::rc::Rc::new(move || {
                if seeding.get() {
                    return;
                }
                if let Some(cb) = sink.borrow().as_ref() {
                    let (start, end) = buf.bounds();
                    let caret = buf.iter_at_mark(&buf.get_insert()).offset();
                    cb(buf.text(&start, &end, true).as_str(), caret);
                }
            });
            let on_text = notify.clone();
            multiline_buffer.connect_changed(move |_| on_text());
            multiline_buffer.connect_notify_local(Some("cursor-position"), move |_, _| notify());
        }
        {
            // Reapply the style tag across the whole buffer on every content
            // change, because a `GtkTextBuffer` does not extend a tag to text
            // typed at its edges the way a single Pango attribute list applies
            // to everything a `gtk::Text` draws -- see `editor_multiline_tag`'s
            // doc. Fires on `changed`, not on `insert-text`/`delete-range`,
            // because those run *before* the edit and a range spanning
            // start/end taken then would miss the very text just inserted.
            // Separate handler from the outward-sync one above so a keystroke
            // is both retagged and pushed to the engine, not one or the other.
            let tag = editor_multiline_tag.clone();
            multiline_buffer.connect_changed(move |buf| {
                let (start, end) = buf.bounds();
                buf.apply_tag(&tag, &start, &end);
            });
        }
        text_layer.put(&editor_multiline_scroll, 0.0, 0.0);

        overlay.add_overlay(&text_layer);
        toolbar.set_content(Some(&overlay));

        // Clamped before the window exists, because a default size larger than
        // the screen is not something the compositor will correct for you: it
        // maps the toplevel at the size asked for and the far edge simply ends
        // up past the end of the monitor. On a dual-head desktop that reads as
        // the window bleeding onto the second screen, which is how this was
        // first reported.
        let (w, h) = match smallest_monitor() {
            Some(monitor) => fit_within((width, height), monitor),
            None => (width, height),
        };

        // `adw::Window` always decorates itself and has no way to be asked not
        // to, so letting the compositor do it means not being one.
        let window: gtk::Window = if server_side {
            gtk::Window::builder().title(title).default_width(w).default_height(h).child(&toolbar).build()
        } else {
            adw::Window::builder().title(title).default_width(w).default_height(h).content(&toolbar).build().upcast()
        };
        disable_gtk_inspector(&window);
        // Tells the launcher's startup watchdog that there is nothing to
        // report. Harmless in `cordial-run`, which never arms it.
        window.connect_map(|_| crate::startup_watch::mapped());

        HostWindow {
            window,
            server_side,
            anchor,
            header,
            toolbar,
            content: content.as_ref().clone(),
            text_layer,
            note,
            editor,
            editor_css,
            title_bar: std::rc::Rc::new(std::cell::Cell::new(crate::title_bar::TitleBar::Default)),
            compact_css: gtk::CssProvider::new(),
            editor_rect: std::cell::Cell::new(None),
            editor_multiline,
            editor_multiline_scroll,
            editor_multiline_seeding,
            editor_multiline_tag,
            editor_active_multiline: std::cell::Cell::new(false),
            canvas_see_through: std::cell::Cell::new(false),
            opaque_unsized: std::cell::Cell::new(false),
            region_sizes: std::cell::Cell::new(None),
            resized_at: std::cell::Cell::new(None),
            canvas_rect: std::cell::Cell::new(None),
            last_cutout: std::cell::Cell::new(None),
            dialog_up: std::cell::Cell::new(false),
            canvas_in_input_region: std::cell::Cell::new(false),
            present_probe: std::cell::RefCell::new(None),
            editor_seeding,
            editor_changed,
            editor_activated,
            editor_font_family: std::cell::RefCell::new(None),
        }
    }

    pub fn window(&self) -> &gtk::Window {
        &self.window
    }

    /// Physical pixels per logical pixel for this toplevel, 1.25 on a 125%
    /// output.
    ///
    /// The surface's scale and not the widget's: `gtk_widget_get_scale_factor`
    /// rounds 125% up to 2, which had the engine drawing 2.56 times the pixels
    /// the panel has.
    pub fn scale(&self) -> f64 {
        self.window.surface().map_or(1.0, |s| s.scale())
    }

    /// Wait for the compositor to say which output the window is on, which is
    /// also when it says what scale that output has.
    ///
    /// The engine reads its density once, so a scale that arrives after it has
    /// started is a scale it never hears about. No client can ask in advance
    /// where a window will open. A window opened on a hidden workspace may get
    /// no answer at all, hence the timeout.
    pub fn wait_for_output(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let display = WidgetExt::display(&self.window);
        loop {
            self.pump();
            if self.window.surface().is_some_and(|s| display.monitor_at_surface(&s).is_some()) {
                // The scale is a separate event from the output; a round trip
                // collects it if it is still on the wire.
                display.sync();
                self.pump();
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The logical size of the monitor this window is on.
    pub fn monitor_size(&self) -> Option<(i32, i32)> {
        let surface = self.window.surface()?;
        let g = WidgetExt::display(&self.window).monitor_at_surface(&surface)?.geometry();
        Some((g.width(), g.height()))
    }

    /// Whether the compositor draws this window's title bar.
    pub fn server_side(&self) -> bool {
        self.server_side
    }

    pub fn header(&self) -> &adw::HeaderBar {
        &self.header
    }

    pub fn toolbar(&self) -> &adw::ToolbarView {
        &self.toolbar
    }

    pub fn present(&self) {
        self.window.present();
    }

    /// Name the font family the editor should draw with.
    ///
    /// The runtime supplies this because it is the side that can reach the
    /// APK; this window only knows it wants to match whatever the engine uses.
    /// `None` leaves Pango to pick, which is the desktop UI font and visibly
    /// not what the engine drew -- acceptable as a fallback, never as the
    /// intent.
    pub fn set_editor_font_family(&self, family: Option<String>) {
        *self.editor_font_family.borrow_mut() = family;
    }

    /// Install a callback for edits the user makes in the editor.
    ///
    /// The runtime owns the push to the engine, because it owns the JNI handle
    /// and the decision about `pass_text` versus
    /// `syncTextboxTextAndCursorPosition2`. This window owns the widget and
    /// knows nothing about either.
    ///
    /// Text and caret arrive together and never separately, because the engine
    /// is told them together and a caret reported for text the engine has not
    /// seen yet is a caret past the end of the string it holds.
    pub fn connect_editor_changed<F: Fn(&str, i32) + 'static>(&self, f: F) {
        *self.editor_changed.borrow_mut() = Some(Box::new(f));
    }

    /// Install a callback for Enter in the single-line editor.
    ///
    /// This is the editor action Android's IME sends a single-line `EditText`;
    /// the runtime owns what it means (sync the final text, tell the engine),
    /// because the engine, not this window, decides whether the box then loses
    /// focus or clears. The multi-line editor has no equivalent: GTK inserts
    /// the newline into its buffer, `connect_editor_changed` reports it like
    /// any other edit, and what the engine does with a newline is its own.
    pub fn connect_editor_activate<F: Fn() + 'static>(&self, f: F) {
        *self.editor_activated.borrow_mut() = Some(Box::new(f));
    }

    /// The development control surface's `paste`: insert `text` at the caret,
    /// replacing a selection as Ctrl+V would.
    ///
    /// `delete_selection` then `insert_text` is what GTK's own paste does, and both
    /// emit the widget's signals synchronously, so `connect_editor_changed`'s
    /// callback has run when this returns. No `editor_seeding` guard: this is input,
    /// not seeding. The cursor is set explicitly because `insert_text`'s placement
    /// is not documented.
    ///
    /// The caller has checked that a box has focus.
    ///
    /// **Flattens newlines to spaces**: `input::flatten_for_field` keeps `\n` for
    /// the multi-line widget, and this is the single-line one. UNVERIFIED whether
    /// `gtk::Text` would have dropped it unaided.
    pub fn editor_paste_at_caret(&self, text: &str) -> usize {
        let text = text.replace('\n', " ");
        self.editor.delete_selection();
        let mut pos = self.editor.position();
        self.editor.insert_text(&text, &mut pos);
        self.editor.set_position(pos);
        self.editor.text().chars().count()
    }

    /// The development control surface's `settext`: replace the field's
    /// whole contents and place the caret at the end.
    ///
    /// Deliberately not select-all followed by [`Self::editor_paste_at_caret`]
    /// -- see `clipboard::set_text`'s doc for why a test seam with no
    /// user-reachable equivalent is the more honest shape here. Same
    /// synchronous signal path as the paste above, and the same newline
    /// flattening.
    pub fn editor_set_text(&self, text: &str) -> usize {
        let text = text.replace('\n', " ");
        self.editor.set_text(&text);
        self.editor.set_position(text.chars().count() as i32);
        self.editor.text().chars().count()
    }

    /// [`Self::editor_paste_at_caret`]'s multi-line counterpart: insert at the
    /// buffer's own caret (`GtkTextBuffer::insert_at_cursor`), after removing
    /// a selection first exactly as `gtk::Text`'s does. Newlines in `text` are
    /// kept -- this is the path a multi-line box's `paste`/`settext` actually
    /// takes, and flattening them the way the single-line method above does
    /// would defeat the entire point of routing here instead.
    ///
    /// Caller has checked a box has focus and that it is multi-line.
    pub fn editor_multiline_paste_at_caret(&self, text: &str) -> usize {
        let buffer = self.editor_multiline.buffer();
        buffer.delete_selection(false, true);
        buffer.insert_at_cursor(text);
        buffer.char_count() as usize
    }

    /// [`Self::editor_set_text`]'s multi-line counterpart: replace the whole
    /// buffer and place the caret at the end.
    pub fn editor_multiline_set_text(&self, text: &str) -> usize {
        let buffer = self.editor_multiline.buffer();
        buffer.set_text(text);
        let end = buffer.end_iter();
        buffer.place_cursor(&end);
        buffer.char_count() as usize
    }

    /// Which editor [`Self::set_text_overlay`] last showed -- `true` for
    /// [`Self::editor_multiline`], `false` for [`Self::editor`] or for no box
    /// focused at all. What the runtime's devctl `paste`/`settext` reads to
    /// decide which of the two pairs of methods above to call.
    pub fn editor_multiline_active(&self) -> bool {
        self.editor_active_multiline.get()
    }

    /// Place (or hide) the desktop equivalent of Android's transparent
    /// `EditText` over the engine canvas. The caller controls subsurface
    /// stacking; this method only updates GTK's parent surface.
    ///
    /// **The widget owns the text; this seeds it.** Android's own `EditText` is
    /// the authoritative buffer and syncs to the engine, and that is the shape
    /// being imitated. So the text passed in is written only when it differs
    /// from what the widget already holds -- a blind `set_text` on every pump
    /// tick would reset the selection, fight the user's caret, and echo back
    /// through [`Self::connect_editor_changed`] as though they had typed it.
    pub fn set_text_overlay(&self, overlay: Option<TextOverlay<'_>>) {
        let Some(overlay) = overlay else {
            self.editor.set_visible(false);
            self.editor_multiline_scroll.set_visible(false);
            self.text_layer.set_can_target(false);
            self.editor_rect.set(None);
            self.editor_active_multiline.set(false);
            // Seeded, not typed: clearing on blur must not reach the engine as
            // an edit that empties the box the user just finished filling in.
            self.editor_seeding.set(true);
            self.editor.set_text("");
            self.editor_seeding.set(false);
            self.editor_multiline_seeding.set(true);
            self.editor_multiline.buffer().set_text("");
            self.editor_multiline_seeding.set(false);
            self.refresh_input_region();
            self.window.queue_draw();
            return;
        };

        let (x, y) = (overlay.x.round() as i32, overlay.y.round() as i32);
        let (w, h) = (overlay.width.max(1.0).round() as i32, overlay.height.max(1.0).round() as i32);

        // Colours and size, as CSS rather than Pango attributes, because the
        // caret is the reason. GTK paints it from the CSS `caret-color`, which
        // defaults to the themed text colour and takes no notice of a Pango
        // foreground override -- so an attribute-styled editor on Roblox's
        // light search field drew dark text with the theme's white caret,
        // invisible on exactly the field it was in. Both editors share one
        // sheet: only one of them is ever visible, so there is nothing to
        // disambiguate by restricting the selector to whichever is active.
        let rgb = format!(
            "#{:02x}{:02x}{:02x}",
            (overlay.text_color >> 16) & 0xff,
            (overlay.text_color >> 8) & 0xff,
            overlay.text_color & 0xff
        );
        self.editor_css.load_from_string(&editor_colour_sheet(&rgb));

        self.editor_active_multiline.set(overlay.multiline);
        // Each branch may adjust `y`/`h` for its own vertical placement rule
        // (`vertical_placement` for the single-line widget, `multiline_placement`
        // -- a no-op -- for the multi-line one) and hands back the rectangle it
        // actually drew at, which is what the input-region punch below must
        // match. Using the pre-adjustment `(x, y, w, h)` here instead would
        // reopen the coordinate-space bug `the_editor_is_clickable_where_it_is_drawn`
        // regression-tests: a `Top`- or `Bottom`-aligned single-line box would
        // punch a hole for its full height while the widget itself only drew
        // (and could only be clicked) inside the shrunk strip.
        let placed = if overlay.multiline {
            self.editor.set_visible(false);
            self.set_multiline_overlay(&overlay, x, y, w, h)
        } else {
            self.editor_multiline_scroll.set_visible(false);
            self.set_singleline_overlay(&overlay, x, y, w, h)
        };

        self.text_layer.set_can_target(true);
        self.editor_rect.set(Some(placed));
        self.refresh_input_region();
        self.window.queue_draw();
    }

    /// [`Self::set_text_overlay`]'s single-line branch: place and style
    /// [`Self::editor`]. Split out so the multi-line branch below is not
    /// buried inside it -- the two widgets share nothing past the colour CSS
    /// and the rectangle already handled by the caller.
    fn set_singleline_overlay(
        &self,
        overlay: &TextOverlay<'_>,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    ) -> (i32, i32, i32, i32) {
        // `new_size_absolute`, not `new`: the engine's `fontSize` is in the same units
        // as `x`, `y`, `width` and `height`, which are placed without conversion, so
        // it must not get a DPI conversion either.
        //
        // **Not a CSS `font-size`**: that is scaled by the desktop's text-scaling
        // factor, and the text grew when a box was focused.
        let attrs = gtk::pango::AttrList::new();
        attrs.insert(gtk::pango::AttrSize::new_size_absolute(
            (overlay.font_size.max(1.0) * gtk::pango::SCALE as f32).round() as i32,
        ));
        // **The family matters as much as the size**, or focusing a box redraws the
        // string in the desktop's UI font. The box's own family wins, since a game may
        // restyle one TextBox; the process-wide one is the fallback and still works
        // when the APK's font table cannot be read.
        //
        // Weight and style are applied only with a family, or they would restyle the
        // desktop font.
        let per_box = overlay.font_family;
        let process_wide = self.editor_font_family.borrow();
        if let Some(family) = per_box.or(process_wide.as_deref()) {
            attrs.insert(gtk::pango::AttrString::new_family(family));
        }
        if per_box.is_some() {
            attrs.insert(gtk::pango::AttrInt::new_weight(pango_weight(overlay.font_weight)));
            attrs.insert(gtk::pango::AttrInt::new_style(if overlay.font_italic {
                gtk::pango::Style::Italic
            } else {
                gtk::pango::Style::Normal
            }));
        }
        drop(process_wide);
        self.editor.set_attributes(Some(&attrs));

        // Horizontal alignment. Cheap and idempotent, so it is set on every
        // call rather than only when it changes -- the same editor widget is
        // reused across boxes, and a `Right`-aligned box followed by a
        // `Left`-aligned one has to put this back same as the family and the
        // input purpose below do.
        self.editor.set_alignment(gtk_xalign(overlay.x_alignment));

        // GTK's own masking rather than a string of bullets: the widget then
        // holds the real text, so the caret lands between real characters and
        // a paste or a selection means what it says. Substituting the bullets
        // ourselves would have made the buffer a lie the moment anything
        // measured it.
        self.editor.set_visibility(!overlay.password);

        // **And the purpose, which masking does not imply.** An input method decides
        // what to offer from `input-purpose`, so without it a composing IME may show a
        // candidate window for, and learn, what is typed into a masked field.
        //
        // Set on both branches, because one editor widget serves every box.
        self.editor.set_input_purpose(if overlay.password {
            gtk::InputPurpose::Password
        } else {
            gtk::InputPurpose::FreeForm
        });

        // **There is deliberately no clipboard guard here, and that is not an
        // oversight.** An audit reported that selecting a masked password and
        // pressing Ctrl+C copies it in clear, which would be worth fixing and
        // is not true: the same GTK documentation says the invisible char
        // "will also appear that way when the text in the widget is copied to
        // the clipboard". GTK masks the copy as well as the display.
        //
        // Written down because the fix for the claim is a one-liner that looks
        // obviously correct -- disable `clipboard.copy` for password fields --
        // and would cost a real password field its copy behaviour to defend
        // against nothing.

        if self.editor.text() != overlay.text {
            self.editor_seeding.set(true);
            self.editor.set_text(overlay.text);
            self.editor.set_position(overlay.caret_chars);
            self.editor_seeding.set(false);
        }

        // Vertical alignment. Measured after the attributes above are set,
        // because the natural height this asks for is the *drawn* font's line
        // height, not the engine's `fontSize` before the per-font ratio
        // correction -- see `TextOverlay::font_size`'s own comment for why
        // those differ. `Center` (`y_alignment == 1`, the only value this
        // project has ever measured) leaves `y`/`h` exactly as they arrived,
        // so this changes nothing for every box checked in docs/analysis/log-text-entry.md.
        let (_, natural_h, _, _) = self.editor.measure(gtk::Orientation::Vertical, -1);
        let (y, h) = vertical_placement(overlay.y_alignment, y, h, natural_h);

        self.editor.set_size_request(w, h);
        self.text_layer.move_(&self.editor, x as f64, y as f64);

        // **A bare editor is invisible half the time.** With the engine's own
        // spec it sits on the box and takes the box's colour, which is right.
        // With a synthesised placement it floats over whatever happens to be
        // there -- and Roblox's own search dropdown is white, so white text on
        // it renders nothing at all. Reported as "I don't think it's even
        // drawing"; it was drawing, in white, on white.
        if overlay.fallback {
            self.editor.add_css_class("cordial-text-fallback");
        } else {
            self.editor.remove_css_class("cordial-text-fallback");
        }

        self.editor.set_visible(true);
        if !self.editor.has_focus() {
            // **`grab_focus_without_selecting`, and the difference is not
            // cosmetic.** GTK's `gtk-entry-select-on-focus` is on by default,
            // so a plain `grab_focus` on a text widget selects its entire
            // contents. The editor then comes up with everything selected and
            // the very next keystroke *replaces* the lot -- so focusing a box
            // that already had text in it and typing one character threw the
            // rest away. Reported as two separate symptoms that turned out to
            // be one bug: "text gets too big when selected" (that is the
            // selection highlight, on all of it) and "when you deselect and
            // select it again, it clears everything once you type".
            //
            // Measured: a sign-in username field holding `abcdefZ`, one real
            // keystroke through the compositor, and the engine afterwards
            // reported the box as one byte long.
            self.editor.grab_focus_without_selecting();
        }
        // **Nothing here touches the selection, and that is deliberate.**
        // There used to be a "collapse any stray selection" line, added to
        // belt-and-brace the select-on-focus fix above. It destroyed every
        // selection the user made: selecting text moves the cursor, moving the
        // cursor notifies, notifying pushes to the engine, pushing repaints the
        // overlay, and the repaint ran the collapse. Ctrl+A appeared to do
        // nothing and dragging across text would not highlight it.
        // `grab_focus_without_selecting` already handles the only case that
        // needed handling. The widget owns its selection.
        (x, y, w, h)
    }

    /// [`Self::set_text_overlay`]'s multi-line branch: place and style
    /// [`Self::editor_multiline`].
    ///
    /// Mirrors [`Self::set_singleline_overlay`], except that styling goes through
    /// [`Self::editor_multiline_tag`] (`gtk::TextView` has no `set_attributes`),
    /// the rectangle is never shrunk ([`multiline_placement`]), and there is no
    /// password masking: no masked box has been seen reporting `multiline=1`, and
    /// drawing one unmasked beats drawing nothing.
    fn set_multiline_overlay(&self, overlay: &TextOverlay<'_>, x: i32, y: i32, w: i32, h: i32) -> (i32, i32, i32, i32) {
        let tag = &self.editor_multiline_tag;
        tag.set_size((overlay.font_size.max(1.0) * gtk::pango::SCALE as f32).round() as i32);
        let per_box = overlay.font_family;
        let process_wide = self.editor_font_family.borrow();
        tag.set_family(per_box.or(process_wide.as_deref()));
        drop(process_wide);
        if per_box.is_some() {
            tag.set_weight(overlay.font_weight);
            tag.set_style(if overlay.font_italic { gtk::pango::Style::Italic } else { gtk::pango::Style::Normal });
        } else {
            // Put the weight/style back to the tag's own unset state, the
            // same reasoning as `gtk::Text`'s attribute list starting empty
            // each call: a restyled box followed by an unstyled one must not
            // carry the first box's weight over.
            tag.set_weight(400);
            tag.set_style(gtk::pango::Style::Normal);
        }

        self.editor_multiline.set_justification(gtk_justification(overlay.x_alignment));
        self.editor_multiline.set_wrap_mode(if overlay.text_wrapped {
            gtk::WrapMode::WordChar
        } else {
            gtk::WrapMode::None
        });

        let buffer = self.editor_multiline.buffer();
        let (start, end) = buffer.bounds();
        if buffer.text(&start, &end, true).as_str() != overlay.text {
            self.editor_multiline_seeding.set(true);
            buffer.set_text(overlay.text);
            // Inside the guard, as `gtk::Text`'s `set_position` is. Placed
            // after it, the move from where `set_text` left the cursor to
            // `overlay.caret_chars` fired the cursor signal unguarded and sent
            // the text the engine had just pushed straight back to it.
            let at = buffer.iter_at_offset(overlay.caret_chars.max(0));
            buffer.place_cursor(&at);
            self.editor_multiline_seeding.set(false);
        }
        // The tag is reapplied on every text change too (see the
        // `connect_changed` handler installed in `Self::new`), which is what
        // keeps newly typed characters styled; this covers the seed above and
        // the case where only the styling changed and the text did not, which
        // would fire no `changed` signal to trigger that handler.
        let (start, end) = buffer.bounds();
        buffer.apply_tag(tag, &start, &end);
        // Caret placement, mirroring `gtk::Text::set_position` above: only
        // meaningful right after a reseed, since `edit_text_buffer`'s own
        // caret tracking is what moves it the rest of the time and this would
        // otherwise fight the user's own cursor on every pump tick.
        let target = buffer.iter_at_offset(overlay.caret_chars.max(0));
        if buffer.iter_at_mark(&buffer.get_insert()).offset() != target.offset() {
            buffer.place_cursor(&target);
        }

        // `multiline_placement` rather than the box's `(y, h)` inline: see its
        // own doc for why a multi-line box is never shrunk to a line height,
        // and why that decision has its own named, tested function rather
        // than being folded back into this one.
        let (y, h) = multiline_placement(y, h);
        self.editor_multiline_scroll.set_size_request(w, h);
        self.text_layer.move_(&self.editor_multiline_scroll, x as f64, y as f64);

        if overlay.fallback {
            self.editor_multiline_scroll.add_css_class("cordial-text-fallback");
        } else {
            self.editor_multiline_scroll.remove_css_class("cordial-text-fallback");
        }

        self.editor_multiline_scroll.set_visible(true);
        if !self.editor_multiline.has_focus() {
            // `gtk::TextView` has no `gtk-entry-select-on-focus` equivalent --
            // that setting is `GtkEntry`'s -- so a plain `grab_focus` here
            // does not select the field's contents the way it would on
            // `gtk::Text`. UNVERIFIED against a real multi-line box; see
            // docs/analysis/log-text-entry.md.
            self.editor_multiline.grab_focus();
        }
        (x, y, w, h)
    }

    /// The `wl_display` GTK opened, as a raw pointer.
    ///
    /// Everything Cordial does natively — the engine's own `wl_surface`, the
    /// `wl_subsurface` that parents it here, Mesa's Vulkan WSI and its EGL
    /// winsys — has to be on *this* connection and no other. Wayland object
    /// ids are scoped to the connection that made them, so a second connection
    /// would produce buffers that can never be attached to this surface. That
    /// is why this is exposed rather than the runtime opening its own.
    pub fn wl_display(&self) -> Option<*mut c_void> {
        let display = WidgetExt::display(&self.window).downcast::<gdk4_wayland::WaylandDisplay>().ok()?;
        display.wl_display_raw().map(std::ptr::NonNull::as_ptr)
    }

    /// GDK's own `wl_pointer` for the default seat, borrowed as a raw pointer.
    ///
    /// A Wayland client may create more than one `wl_pointer` from one seat,
    /// but GDK's is the object that owns the desktop cursor for this GTK
    /// window. Pointer constraints attached to a second object can receive a
    /// `locked` event without constraining GDK's cursor, which leaves the host
    /// pointer free to cross the window edge while the engine's cursor stays
    /// centred. The runtime borrows this object for its relative-pointer and
    /// constraint requests; ownership and destruction remain with GDK.
    pub fn wl_pointer(&self) -> Option<*mut c_void> {
        let display = WidgetExt::display(&self.window);
        let pointer = display.default_seat()?.pointer()?;
        let pointer = pointer.downcast::<gdk4_wayland::WaylandDevice>().ok()?;
        pointer.wl_pointer_raw().map(std::ptr::NonNull::as_ptr)
    }

    /// The toplevel's own `wl_surface` — the parent the engine's surface is
    /// made a subsurface of. `None` until the window has been presented and
    /// GTK has realised it, which is what [`Self::wait_until_mapped`] waits
    /// for.
    pub fn wl_surface(&self) -> Option<*mut c_void> {
        let surface = self.window.surface()?;
        let surface = surface.downcast::<gdk4_wayland::WaylandSurface>().ok()?;
        surface.wl_surface_raw().map(std::ptr::NonNull::as_ptr)
    }

    /// Make the window see-through so a lowered engine subsurface is visible, or
    /// opaque again when it is raised back.
    ///
    /// Paired with `set_engine_stacking`: GTK paints the window background across
    /// the canvas area, so declaring the region non-opaque is not enough.
    ///
    /// Deliberately not the default state (a transparent toplevel is invisible once
    /// the engine stops painting).
    pub fn set_dialog_up(&self, up: bool) {
        if self.dialog_up.replace(up) == up {
            return;
        }
        self.refresh_input_region();
    }

    pub fn set_canvas_in_input_region(&self, on: bool) {
        if self.canvas_in_input_region.replace(on) == on {
            return;
        }
        self.refresh_input_region();
    }

    pub fn set_canvas_see_through(&self, on: bool) {
        if on {
            // **Every layer, not just the window.** Making the toplevel
            // transparent is not enough: `AdwToolbarView` sits between the
            // window and the canvas and paints `@window_bg_color` of its own,
            // so a lowered canvas stayed hidden behind a flat sheet of
            // #222226 while the engine went on presenting at sixty frames a
            // second. Measured in an experience with the chat box focused --
            // the whole window that colour, `presents` climbing 39138 to
            // 39321, and the game reappearing the instant the canvas was
            // raised again.
            //
            // fb67d71 measured the single-selector version working, and it
            // does on the pages where something else in the tree happens to be
            // transparent already. In an experience it is not.
            self.window.add_css_class("cordial-canvas-below");
        } else {
            self.window.remove_css_class("cordial-canvas-below");
        }
        self.canvas_see_through.set(on);
        // Both regions, now, rather than waiting for a geometry sync that may
        // never come -- see `refresh_opaque_region`.
        self.refresh_opaque_region();
        self.refresh_input_region();
    }

    /// Rebuild and apply the input region.
    ///
    /// **This is the only place the input region is written, and it must stay so.**
    /// A second writer for the editor's hole was overwritten on every pump tick, so
    /// clicks into the text field did not land. Called when either the canvas or the
    /// editor moves: no hole for the editor swallows its clicks, and a hole with no
    /// editor in it drops the game's.
    ///
    /// The opaque region is a different shape: the editor is drawn transparent over
    /// the canvas, so it stays part of that cut-out.
    fn refresh_input_region(&self) {
        let Some(surface) = self.window.surface() else { return };
        let Some(canvas) = self.canvas_rect.get().or_else(|| self.content_rect()) else { return };
        let region = input_region(
            (surface.width(), surface.height()),
            canvas,
            self.editor_rect.get(),
            claims_whole_window(self.dialog_up.get(), self.canvas_in_input_region.get(), self.canvas_see_through.get()),
        );
        surface.set_input_region(Some(&region));
    }

    /// Record where the engine's canvas is, then rewrite both regions.
    ///
    /// The canvas rectangle is cut from the opaque region so the compositor paints
    /// a lowered engine underneath, and from the input region so it can be clicked
    /// there.
    ///
    /// Called from `sync_canvas_geometry` on every allocation change, because GTK
    /// recomputes its own regions on resize and would silently revert a region set
    /// once.
    pub fn set_canvas_cutout(&self, x: i32, y: i32, w: i32, h: i32) {
        if w <= 0 || h <= 0 {
            return;
        }
        self.canvas_rect.set(Some((x, y, w, h)));
        let key = self.window.surface().and_then(|surface| {
            let (sw, sh) = (surface.width(), surface.height());
            let (ww, wh) = (self.window.width(), self.window.height());
            let (dx, dy) = self.window.surface_transform();
            (sw > 0 && sh > 0 && ww > 0 && wh > 0).then(|| CutoutKey {
                canvas: (x, y, w, h),
                surface: (sw, sh),
                window: (ww, wh),
                transform: (dx.to_bits(), dy.to_bits()),
            })
        });
        let previous = self.last_cutout.replace(key);
        let unchanged = key.is_some() && previous == key;
        if !unchanged {
            self.refresh_opaque_region();
        }
        // The input region is refreshed on every tick, cached key or not. GTK
        // replaces the toplevel's input region whenever it lays the window out
        // again, at an unchanged size too, so a matching key says nothing about
        // whether the region the compositor holds is still ours. Skipping the
        // refresh left the canvas swallowing no clicks while a text box was
        // focused. GDK drops a region identical to the one already set, so the
        // call is cheap when nothing moved.
        self.refresh_input_region();
    }

    /// Tell the compositor which part of the parent surface it may skip.
    ///
    /// **Call this when stacking changes as well as when geometry does.** Lowering
    /// the canvas moves nothing, so a region written only on geometry syncs still
    /// says fully opaque, the compositor skips the subsurface underneath and the
    /// window is a flat sheet of the background colour whatever GTK paints
    /// (ADR-029).
    fn refresh_opaque_region(&self) {
        let Some(surface) = self.window.surface() else { return };
        match self.compute_opaque_region() {
            // Nothing computable yet (no surface size, no canvas rectangle) --
            // leave whatever was set before rather than guessing.
            None => {}
            // Explicitly nothing opaque -- an unsized window, or one too small
            // to inset by the corner radius. See `compute_opaque_region`.
            Some(None) => {
                #[allow(deprecated)]
                surface.set_opaque_region(None);
            }
            Some(Some(region)) => {
                // Deprecated since GDK 4.16, which computes its own from the
                // render tree -- and its own answer is "the whole surface",
                // because the drawing area being transparent is not something
                // it can see through to a subsurface with.
                #[allow(deprecated)]
                surface.set_opaque_region(Some(&region));
            }
        }
    }

    /// The region [`Self::refresh_opaque_region`] would treat as opaque, computed
    /// but not sent.
    ///
    /// Split out so [`Self::opaque_region_rects`] can give the same shape to
    /// `android::wayland::WaylandWindow::set_engine_stacking`, which sends it in the
    /// commit that lowers the canvas.
    ///
    /// `None`: nothing to say, leave the region alone (no surface, no canvas
    /// rectangle, or a `cairo::Region` failure). `Some(None)`: nothing is opaque (an
    /// unsized or too-small window). `Some(Some(region))`: the window, corner-safe,
    /// minus the canvas.
    fn compute_opaque_region(&self) -> Option<Option<gtk::cairo::Region>> {
        let surface = self.window.surface()?;
        let (sw, sh) = (surface.width(), surface.height());
        if sw <= 0 || sh <= 0 {
            return None;
        }

        // The canvas rectangle is not opaque while it is lowered, so the
        // subsurface can show through it. This used to be answered with
        // `None` for the *entire surface* whenever the canvas was see-through,
        // not just the canvas rectangle -- which told the compositor the
        // header bar and every other pixel were also possibly transparent.
        // GTK still paints the header bar solidly (see the `headerbar` rule
        // above, deliberately left out of `cordial-canvas-below`), so nothing
        // there actually changed -- only what the compositor was told about
        // it, and reported as the title bar turning translucent the moment a
        // text box took focus. The fix is the same punch-out below regardless
        // of that state: the whole window opaque, the canvas rectangle
        // subtracted out of it. The subsurface only ever needed *its own
        // rectangle* excluded to show through, not the rest of the frame.
        let (x, y, w, h) = self.canvas_rect.get()?;

        // The window, not the surface. A GTK surface carries the client-side
        // decoration shadow -- a translucent margin around a floating window --
        // and declaring that opaque means the compositor does not repaint what
        // is behind it, so the window drags a stale halo around with it.
        // Measured under sway with the window floated: surface 1636x911
        // against window 1596x871, forty pixels in each axis.
        let (dx, dy) = self.window.surface_transform();
        let (ww, wh) = (self.window.width(), self.window.height());
        let Some((ox, oy, ow, oh)) = opaque_bounds(ww, wh, sw, sh, dx, dy) else {
            // **No usable window size means claim nothing, not the whole surface.** The
            // surface carries the decoration shadow, and declaring it opaque leaves the
            // window borderless until something makes GDK recompute. `GtkWindow::width`
            // reads zero while unmapped, so a minimise gets here with a live surface.
            // `None` costs a little overdraw.
            if !self.opaque_unsized.replace(true) {
                tracing::debug!(
                    target: "window",
                    "no window size to build an opaque region from (window {ww}x{wh}, surface {sw}x{sh}); claiming nothing until it has one"
                );
            }
            return Some(None);
        };
        if self.opaque_unsized.replace(false) {
            tracing::debug!(target: "window", "window size is back ({ww}x{wh}); opaque region rebuilt");
        }

        // Never claim more than the toolbar view painted. The window's reported
        // size can run ahead of what GTK has laid out while it shrinks, and a
        // claim past the painted edge shows the buffer's transparent black
        // beside the header's rounded corner.
        let (ox, oy, ow, oh) = match self.toolbar.compute_bounds(&self.window) {
            Some(b) => intersect_rects(
                (ox, oy, ow, oh),
                (
                    (b.x() as f64 + dx).ceil() as i32,
                    (b.y() as f64 + dy).ceil() as i32,
                    b.width().floor() as i32,
                    b.height().floor() as i32,
                ),
            ),
            None => (ox, oy, ow, oh),
        };

        // The corners are left out; see `corner_safe_rects`.
        let rects = corner_safe_rects(ox, oy, ow, oh, WINDOW_CORNER_RADIUS);
        let Some((fx, fy, fw, fh)) = rects.first().copied() else {
            return Some(None);
        };
        let opaque = gtk::cairo::Region::create_rectangle(&gtk::cairo::RectangleInt::new(fx, fy, fw, fh));
        for (rx, ry, rw, rh) in rects.iter().skip(1) {
            if opaque.union_rectangle(&gtk::cairo::RectangleInt::new(*rx, *ry, *rw, *rh)).is_err() {
                return None;
            }
        }
        if opaque.subtract_rectangle(&gtk::cairo::RectangleInt::new(x, y, w, h)).is_err() {
            return None;
        }
        Some(Some(opaque))
    }

    /// [`Self::compute_opaque_region`]'s answer as plain surface-coordinate
    /// rectangles, for `android::wayland::WaylandWindow::set_engine_stacking`
    /// to send over the raw wire.
    ///
    /// Collapses the "leave it alone" and "explicitly nothing" cases together
    /// -- both mean "claim nothing opaque" to a caller that, unlike
    /// [`Self::refresh_opaque_region`], must send *something* in this commit
    /// and cannot defer to a later one.
    pub fn opaque_region_rects(&self) -> Vec<(i32, i32, i32, i32)> {
        let Some(region) = self.compute_opaque_region().flatten() else { return Vec::new() };
        (0..region.num_rectangles())
            .map(|i| {
                let r = region.rectangle(i);
                (r.x(), r.y(), r.width(), r.height())
            })
            .collect()
    }

    /// Whether the compositor currently considers this window focused.
    ///
    /// `xdg_toplevel`'s `activated` state, which GDK reports as
    /// `GdkToplevelState::FOCUSED`. `None` means there is no toplevel yet, on
    /// the same footing as [`Self::visible`].
    pub fn focused(&self) -> Option<bool> {
        let surface = self.window.surface()?;
        let toplevel = surface.downcast::<gtk::gdk::Toplevel>().ok()?;
        Some(toplevel.state().contains(gtk::gdk::ToplevelState::FOCUSED))
    }

    /// Whether the compositor still considers this window visible.
    ///
    /// `None` means there is no toplevel yet, which is not `Some(false)`: the
    /// caller throttles on this and must not throttle a window during bring-up.
    ///
    /// `SUSPENDED` is xdg-shell 6's "not visible, you may stop drawing";
    /// `MINIMIZED` is included because a compositor may report only that. Measured
    /// here with `looper::pump`'s `minimise` script action; what a compositor
    /// reports for a *covered* window is not established.
    pub fn visible(&self) -> Option<bool> {
        let surface = self.window.surface()?;
        let toplevel = surface.downcast::<gtk::gdk::Toplevel>().ok()?;
        let hidden = gtk::gdk::ToplevelState::MINIMIZED | gtk::gdk::ToplevelState::SUSPENDED;
        Some(!toplevel.state().intersects(hidden))
    }

    /// The toplevel's whole state, for the instrumented run that established
    /// what [`Self::visible`] can actually see, and for the line
    /// [`Self::present_probe_report`] prints when a frame does not arrive.
    pub fn toplevel_state(&self) -> Option<gtk::gdk::ToplevelState> {
        let surface = self.window.surface()?;
        Some(surface.downcast::<gtk::gdk::Toplevel>().ok()?.state())
    }

    /// Minimise or restore the window from code, for the same reason
    /// [`Self::set_fullscreen`] exists and under the same rule: the visibility
    /// signal cannot be tested by clicking the real control, because every
    /// route that would do the clicking injects at the compositor and lands on
    /// the developer's session.
    pub fn set_minimised(&self, on: bool) {
        if on {
            self.window.minimize();
        } else {
            self.window.present();
        }
    }

    /// The physical size in millimetres of the monitor this window is on (not the
    /// first in the list), which the engine uses to judge how large its interface
    /// looks.
    ///
    /// `None` when there is no surface yet or the output reports no physical size,
    /// ordinary for virtual and remote ones.
    pub fn monitor_physical_mm(&self) -> Option<(i32, i32)> {
        let surface = self.window.surface()?;
        let display = WidgetExt::display(&self.window);
        let monitor = display.monitor_at_surface(&surface)?;
        let (w, h) = (monitor.width_mm(), monitor.height_mm());
        (w > 0 && h > 0).then_some((w, h))
    }

    /// Where the content slot sits inside the toplevel's surface, as
    /// `(x, y, width, height)` in surface coordinates.
    ///
    /// A libadwaita window draws its shadow and resize border *inside* its
    /// `wl_surface`, and `wl_subsurface.set_position` is in the parent's surface
    /// coordinates, so without `surface_transform` the engine lands under the
    /// shadow instead of under the header bar.
    pub fn content_rect(&self) -> Option<(i32, i32, i32, i32)> {
        let bounds = self.content.compute_bounds(&self.window)?;
        let (dx, dy) = self.window.surface_transform();
        let w = bounds.width().round() as i32;
        let h = bounds.height().round() as i32;
        if w <= 0 || h <= 0 {
            return None;
        }
        Some(((bounds.x() as f64 + dx).round() as i32, (bounds.y() as f64 + dy).round() as i32, w, h))
    }

    /// Run whatever GTK has queued, without blocking.
    ///
    /// Bounded rather than "until nothing is pending": GTK's frame clock can
    /// keep a main context permanently ready while an animation runs, and this
    /// is called from inside the engine's own message pump, which must return.
    pub fn pump(&self) {
        let ctx = glib::MainContext::default();
        for _ in 0..32 {
            if !ctx.iteration(false) {
                break;
            }
        }
        self.refresh_regions_on_resize();
    }

    /// Rewrite both regions when the window or surface changed size.
    ///
    /// The canvas cut-out only moves with the canvas, but GDK resends the last
    /// opaque region on every configure, so a shrink leaves a stale one that
    /// paints the header's corner and a strip beside it black.
    fn refresh_regions_on_resize(&self) {
        let Some(surface) = self.window.surface() else { return };
        let now = cordial_window_policy::RegionSizes {
            window: (self.window.width(), self.window.height()),
            surface: (surface.width(), surface.height()),
        };
        if !cordial_window_policy::region_sizes_changed(self.region_sizes.get(), now) {
            // After the last configure nothing else makes GDK send the region,
            // so write it once more and damage the window to carry it.
            if self.resized_at.get().is_some_and(|t| t.elapsed() >= RESIZE_SETTLE) {
                self.resized_at.set(None);
                self.refresh_opaque_region();
                self.refresh_input_region();
                self.queue_commit();
            }
            return;
        }
        self.region_sizes.set(Some(now));
        self.resized_at.set(Some(Instant::now()));
        self.refresh_opaque_region();
        self.refresh_input_region();
    }

    /// Iterate until the window actually exists on the compositor and has been
    /// laid out, or give up.
    ///
    /// Both conditions are needed before a subsurface can be created against
    /// it: `wl_surface` is null until GTK realises the surface, and the content
    /// allocation is zero until the first layout pass, which is what says how
    /// big the engine's surface should be.
    pub fn wait_until_mapped(&self, timeout: Duration) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.wl_surface().is_some() && self.content_rect().is_some() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err("GTK never mapped the window (no wl_surface, or no content allocation)".into());
            }
            self.pump();
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Repaint the toplevel now, rather than on GTK's next frame.
    ///
    /// **Only the `CORDIAL_STACKING_GATE=off` path** (issue #53, ADR-047), kept as
    /// the control; the normal restack waits for a committed frame through
    /// [`Self::arm_present_probe`].
    ///
    /// Lowering the engine's subsurface and turning the background transparent must
    /// reach the compositor together, or one frame shows the engine hidden behind an
    /// opaque parent. A CSS change lands on GTK's next frame while the restack goes
    /// out at once. Best effort: nothing here can force a frame the compositor has
    /// not asked for.
    pub fn repaint_now(&self) {
        self.window.queue_draw();

        // **Wait for the paint, do not merely offer the chance of one.** `pump` runs
        // at most 32 non-blocking iterations, and with a backlog (key repeats while a
        // movement key is held) they are spent on events and the frame clock never
        // ticks, so the canvas was lowered under a still opaque parent.
        //
        // Bounded by time: 40 ms is a couple of missed ticks at 60 Hz, paid only on a
        // stacking change.
        let Some(clock) = self.window.frame_clock() else {
            self.pump();
            return;
        };
        let painted = std::rc::Rc::new(std::cell::Cell::new(false));
        let handler = {
            let painted = painted.clone();
            clock.connect_after_paint(move |_| painted.set(true))
        };
        // Without this the clock does not tick at all when nothing else is
        // animating, and the wait below would spend its whole budget.
        clock.begin_updating();

        let ctx = glib::MainContext::default();
        let started = Instant::now();
        let deadline = started + Duration::from_millis(40);
        while !painted.get() && Instant::now() < deadline {
            if !ctx.iteration(false) {
                // Nothing pending this instant; yield rather than spin a core
                // waiting for a clock tick that is milliseconds away.
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        clock.end_updating();
        clock.disconnect(handler);

        // Logged on the timeout path only, since every textbox focus and blur comes
        // through here; without it a slow frame clock and a broken one look the same.
        // The successful path's timing goes out under `input::text`.
        if !painted.get() {
            tracing::debug!(
                target: "window",
                "repaint_now: no GTK frame landed within 40ms (waited {:?}); the engine restack went out anyway and may show a frame of the wrong layer",
                started.elapsed()
            );
        } else {
            tracing::trace!(target: "input::text", "repaint_now: painted after {:?}", started.elapsed());
        }
    }

    /// Start preparing the window for the canvas to be lowered beneath it, and
    /// begin waiting for proof that the compositor holds the result (issue #53,
    /// ADR-047).
    ///
    /// This only *prepares* (transparent background, both regions, a redraw, the
    /// frame clock kept ticking) and leaves the canvas on top, where the
    /// transparency cannot show. The caller polls
    /// [`Self::present_probe_committed`] and restacks only when it says so, or calls
    /// [`Self::disarm_present_probe`] if it never does.
    pub fn arm_present_probe(&self) {
        // A second arming without a disarm would leak the first handler and the
        // `begin_updating` it holds.
        self.disarm_present_probe(false);
        self.set_canvas_see_through(true);
        self.window.queue_draw();
        let Some(clock) = self.window.frame_clock() else { return };
        let painted = std::rc::Rc::new(std::cell::Cell::new(false));
        let handler = {
            let painted = painted.clone();
            clock.connect_after_paint(move |_| painted.set(true))
        };
        // The clock does not tick when nothing else is animating, and the
        // whole point of this call is that a tick be produced.
        clock.begin_updating();
        *self.present_probe.borrow_mut() = Some(PresentProbe { counter: clock.frame_counter(), painted, handler });
    }

    /// Whether GTK has committed a frame, laid out after
    /// [`Self::arm_present_probe`], that the compositor has presented.
    ///
    /// **`after-paint` is not that**: it fires even for a frame whose render was
    /// skipped, after which no `attach` follows. A frame's timings gain a
    /// presentation time only when `wp_presentation_feedback.presented` arrives,
    /// which requires a commit, and the caller sends none of its own meanwhile.
    ///
    /// With `presentation_reported` false (no `wp_presentation`), `after-paint` is
    /// all there is; that weaker answer is used only then.
    ///
    /// INFERRED: that a frame with a presentation time necessarily attached a
    /// buffer. It follows from the protocol and matches #53's log.
    pub fn present_probe_committed(&self, presentation_reported: bool) -> bool {
        let probe = self.present_probe.borrow();
        let Some(probe) = probe.as_ref() else { return false };
        let Some(clock) = self.window.frame_clock() else { return false };
        if !presentation_reported {
            return probe.painted.get();
        }
        ((probe.counter + 1)..=clock.frame_counter())
            .any(|n| clock.timings(n).is_some_and(|t| t.is_complete() && t.presentation_time() > 0))
    }

    /// Whether [`Self::arm_present_probe`] has run and not been disarmed.
    pub fn is_probe_armed(&self) -> bool {
        self.present_probe.borrow().is_some()
    }

    /// Stop preparing. With `revert`, also give the window its background
    /// back, which is right when the lowering was abandoned and wrong when it
    /// went ahead.
    pub fn disarm_present_probe(&self, revert: bool) {
        if let Some(probe) = self.present_probe.borrow_mut().take() {
            if let Some(clock) = self.window.frame_clock() {
                clock.disconnect(probe.handler);
                clock.end_updating();
            }
        }
        if revert {
            self.set_canvas_see_through(false);
        }
    }

    /// One line of what GTK's frame clock has been doing, for the log line that
    /// says a frame did not arrive. Reading `toplevel_state` here is the check
    /// on the compositor having told the window it is suspended.
    pub fn present_probe_report(&self) -> String {
        let probe = self.present_probe.borrow();
        let Some(clock) = self.window.frame_clock() else { return "no frame clock".into() };
        let armed = probe.as_ref().map_or(-1, |p| p.counter);
        let now = clock.frame_counter();
        let painted = probe.as_ref().is_some_and(|p| p.painted.get());
        let (mut complete, mut presented) = (0, 0);
        for n in (armed + 1).max(clock.history_start())..=now {
            if let Some(t) = clock.timings(n) {
                complete += usize::from(t.is_complete());
                presented += usize::from(t.presentation_time() > 0);
            }
        }
        // The renderer is the first thing to know when this line is read: GTK on
        // its GL renderer inside a process whose engine is running GLES is what
        // never presented in #53, and cairo presented from the same binary.
        let renderer = self
            .window
            .native()
            .and_then(|n| n.renderer())
            .map_or_else(|| "none".to_string(), |r| r.type_().name().to_string());
        format!(
            "renderer {renderer}, frames since arming {}, after-paint seen {painted}, complete {complete}, presented {presented}, toplevel state {:?}",
            now - armed,
            self.toplevel_state()
        )
    }

    /// Ask GTK to repaint and therefore to commit the toplevel.
    ///
    /// `wl_subsurface.set_position` is double-buffered *on the parent*: it does
    /// nothing until the parent is committed, and GTK only commits when it has
    /// drawn. Without this a moved engine surface stays at its old position.
    pub fn queue_commit(&self) {
        self.window.queue_draw();
    }

    /// Show one line near the top of the game for a few seconds.
    ///
    /// A popover, because it is a surface of its own above this window's. A
    /// widget in this window is under the engine's canvas, and showing one means
    /// lowering that (ADR-047). It takes no focus and no input, so the game keeps
    /// the keyboard, a locked pointer and every click.
    pub fn show_note(&self, text: &str) {
        self.hide_note();
        let label = gtk::Label::builder().label(text).accessible_role(gtk::AccessibleRole::Status).build();
        let note = gtk::Popover::builder()
            .child(&label)
            .autohide(false)
            .has_arrow(false)
            .can_focus(false)
            .can_target(false)
            .position(gtk::PositionType::Bottom)
            .css_classes(["cordial-note"])
            .build();
        note.set_parent(&self.content);
        note.set_pointing_to(Some(&gtk::gdk::Rectangle::new(self.content.width() / 2, 16, 1, 1)));
        note.connect_map(|note| {
            // At each layout, after GTK's own handler: that writes the whole
            // popover into the region and undid one set only here.
            if let Some(surface) = note.surface() {
                surface.connect_layout(|surface, _, _| {
                    surface.set_input_region(Some(&gtk::cairo::Region::create()));
                });
            }
        });
        note.popup();
        *self.note.borrow_mut() = Some(note.clone());
        let current = self.note.clone();
        glib::timeout_add_local_once(Duration::from_secs(4), move || {
            if current.borrow().as_ref() == Some(&note) {
                current.borrow_mut().take();
                note.unparent();
            }
        });
    }

    fn hide_note(&self) {
        if let Some(note) = self.note.borrow_mut().take() {
            note.unparent();
        }
    }

    /// Fullscreen the window from code, so the configure path and the swapchain
    /// recreate behind it can be exercised without a click.
    ///
    /// A test cannot press Cordial's fullscreen button: every compositor-level
    /// injection lands on the developer's session, and Wayland has no
    /// window-targeted injection (ADR-011).
    ///
    /// Reached through `android::wayland::instr_set_fullscreen`, from
    /// `looper::pump`'s `CORDIAL_SCRIPT` timeline and the probes under
    /// `crates/cordial-runtime/examples`.
    pub fn set_fullscreen(&self, on: bool) {
        if on {
            self.window.fullscreen();
        } else {
            self.window.unfullscreen();
        }
    }

    /// Change the title-bar preference while the window is up (ADR-044).
    ///
    /// The window keeps the size it has: the bar's height comes out of the
    /// canvas or goes back into it, which reaches the engine as the ordinary
    /// resize it already handles, and the window is not resized to keep the
    /// canvas constant because that would move a window the user placed.
    ///
    /// Honours fullscreen the way the handler in `with_canvas` does: a bar the
    /// user asked to see is not revealed under a fullscreen game.
    pub fn set_title_bar(&self, choice: crate::title_bar::TitleBar) {
        self.title_bar.set(choice);
        self.toolbar.set_reveal_top_bars(reveals_own_bar(self.server_side, choice, self.window.is_fullscreen()));
        // Not gated on fullscreen: the compositor drops its own bar there.
        self.window.set_decorated(!self.server_side || choice.revealed(false));
        self.compact_css.load_from_string(if choice == crate::title_bar::TitleBar::Compact {
            COMPACT_SHEET
        } else {
            ""
        });
        // See the fullscreen handler: a reveal alone need not reach the
        // compositor, so ask for a frame once this call has returned.
        let w = self.window.clone();
        glib::idle_add_local_once(move || w.queue_draw());
    }

    /// The preference in force.
    pub fn title_bar(&self) -> crate::title_bar::TitleBar {
        self.title_bar.get()
    }
}

/// Whether the toplevel's input region should cover the canvas too, which
/// [`input_region`] receives as `modal`.
///
/// Two unrelated reasons, and one exception. A web-view dialog is modal. On
/// KWin the pointer lock is constrained on the toplevel and activates only
/// where the pointer is inside the toplevel's input region, so while the canvas
/// is on top and the lock path wants it (`canvas_in_input_region`) the cut-out
/// must go -- the engine's subsurface keeps its own input region above the
/// parent, so clicks still reach it. Not while the canvas is see-through, which
/// is the editor or a dialog being drawn through it and wants the usual
/// cut-out for the editor's own rectangle.
fn claims_whole_window(dialog_up: bool, canvas_in_input_region: bool, see_through: bool) -> bool {
    cordial_window_policy::claims_whole_window(dialog_up, canvas_in_input_region, see_through)
}

/// The parent surface's input region: everything except the canvas, plus the
/// editor's rectangle handed back.
///
/// **Two coordinate spaces**: `content` is in surface coordinates, `editor` is
/// in the content area's (as `gtk::Fixed::move_` and `NativeTextBoxInfo` use).
/// Offset the editor, or its hole lands a header bar too high: visible text,
/// unclickable.
///
/// `surface` includes any CSD shadow and is widened to cover the content if a
/// configure left it briefly smaller, so the region cannot clip the hole.
fn input_region(
    surface: (i32, i32),
    content: (i32, i32, i32, i32),
    editor: Option<(i32, i32, i32, i32)>,
    modal: bool,
) -> gtk::cairo::Region {
    let (cx, cy, cw, ch) = content;
    let w = surface.0.max(cx + cw);
    let h = surface.1.max(cy + ch);
    let region = gtk::cairo::Region::create_rectangle(&gtk::cairo::RectangleInt::new(0, 0, w, h));
    // **A web-view dialog wants the whole window, so no hole is punched.** An
    // `AdwDialog` draws inside this toplevel over the canvas, and with the hole its
    // buttons' clicks go to the engine. It is modal, as
    // `wayland::pointer::dialog_in_front` enforces on the forwarding side. The
    // editor is different: one widget, so it punches itself back in.
    //
    // **Do not instead give the canvas an empty input region**: with this hole in
    // the parent, clicks then fall through Cordial's window to whatever is behind.
    if modal {
        return region;
    }
    // Subtract rather than build up from the chrome: the header bar is not the
    // only thing outside the canvas, and enumerating the rest by hand would go
    // stale the first time the layout changes.
    let _ = region.subtract_rectangle(&gtk::cairo::RectangleInt::new(cx, cy, cw, ch));
    if let Some((ex, ey, ew, eh)) = editor {
        // Into surface coordinates. See the doc comment: this `+ cx, + cy` is
        // the entire fix for "you cant click on a specific part of it to move
        // the caret".
        region.union_rectangle(&gtk::cairo::RectangleInt::new(cx + ex, cy + ey, ew, eh)).ok();
    }
    region
}

/// How tall the strip of window that keeps the host surface visible is.
///
/// **Zero while the header bar is up, one pixel when it is not.** Without a
/// header bar the opaque engine subsurface covers the GTK surface entirely, so
/// the compositor sends it no frame callbacks or presentation feedback, and the
/// gate in [`cordial_host_core::stacking_gate`] waits for ever. One uncovered
/// pixel is enough. ADR-056.
pub const fn visibility_anchor_height(top_bars_revealed: bool) -> i32 {
    if top_bars_revealed {
        0
    } else {
        1
    }
}

/// [`visibility_anchor_height`], unless `CORDIAL_VISIBILITY_ANCHOR=off`.
///
/// The switch is the control a before-and-after needs from one binary, the same
/// role `CORDIAL_STACKING_GATE=off` plays for the gate. It is read each time so
/// a test can flip it, and nothing but a measurement should set it.
fn anchor_height(top_bars_revealed: bool) -> i32 {
    match std::env::var("CORDIAL_VISIBILITY_ANCHOR").as_deref() {
        Ok("off") | Ok("0") => 0,
        _ => visibility_anchor_height(top_bars_revealed),
    }
}

/// Put the one-pixel strip at the foot of the window, shown exactly while the
/// header bar is not. See [`visibility_anchor_height`].
///
/// A bottom bar rather than a margin on the canvas because the toolbar view
/// already owns the layout the engine's rectangle is read from
/// (`content_rect`), so the content shrinks by the strip without a second
/// source of truth. It paints black rather than the window's background: the
/// background is near white under a light theme, and a white line under a game
/// reads as a defect where a black one reads as the edge of the screen.
fn install_visibility_anchor(toolbar: &adw::ToolbarView) -> gtk::Box {
    let anchor = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    anchor.add_css_class("cordial-visibility-anchor");
    anchor.set_height_request(visibility_anchor_height(false));
    anchor.set_can_target(false);
    anchor.set_visible(anchor_height(toolbar.reveals_top_bars()) > 0);
    toolbar.add_bottom_bar(&anchor);
    // Every writer of the reveal -- the fullscreen handler, the live
    // title-bar setting, `with_canvas` -- goes through the property, so one
    // notify keeps the strip right for all of them.
    let strip = anchor.clone();
    toolbar.connect_reveal_top_bars_notify(move |t| {
        strip.set_visible(anchor_height(t.reveals_top_bars()) > 0);
    });
    anchor
}

/// Whether KWin is drawing a bar over the game window, which is when the strip
/// is not needed: KWin goes on sending frames to a surface its own subsurface
/// covers. sway was measured not to (ADR-056), so this asks for KWin by a
/// protocol only it has. Not in fullscreen or with the bar hidden, where the
/// game can be scanned out directly and that has not been measured. ADR-074.
fn kwin_shows_its_bar(server_side: bool, decorated: bool, fullscreen: bool) -> bool {
    server_side && decorated && !fullscreen && compositor_offers("org_kde_kwin_server_decoration_palette_manager")
}

/// Whether the compositor will draw the game window's title bar (ADR-074).
///
/// Asks for KDE's protocol and not `zxdg_decoration_manager_v1`, because it is
/// the one GTK 4 speaks: on a compositor offering only the latter GTK would
/// decorate a plain window itself, with a bar the Title bar setting cannot
/// restyle. Offering is not preferring: the protocol also carries a default
/// mode, and where that says the client should decorate, GTK does. So this asks
/// GTK what it would do, which a realized window shows by its `csd` class.
///
/// Hyprland offers, prefers to, and then draws no bar. Taking it at its word
/// left the game with no close button and no setting that brought one back, so
/// it is asked for by a protocol only it has, and gets Cordial's bar.
/// `CORDIAL_SERVER_DECORATIONS=off` is the control, and the way back.
fn compositor_draws_the_bar() -> bool {
    if matches!(std::env::var("CORDIAL_SERVER_DECORATIONS").as_deref(), Ok("off") | Ok("0")) {
        return false;
    }
    compositor_offers("org_kde_kwin_server_decoration_manager")
        && !compositor_offers("hyprland_toplevel_export_manager_v1")
        && !gtk_decorates_itself()
}

fn gtk_decorates_itself() -> bool {
    let probe = gtk::Window::new();
    gtk::prelude::WidgetExt::realize(&probe);
    let own = probe.has_css_class("csd") || probe.has_css_class("solid-csd");
    probe.destroy();
    own
}

fn compositor_offers(global: &str) -> bool {
    gtk::gdk::Display::default()
        .and_then(|d| d.downcast::<gdk4_wayland::WaylandDisplay>().ok())
        .is_some_and(|d| d.query_registry(global))
}

/// Whether Cordial's own header bar shows. Never when the compositor draws one.
const fn reveals_own_bar(server_side: bool, choice: crate::title_bar::TitleBar, fullscreen: bool) -> bool {
    !server_side && choice.revealed(fullscreen)
}

/// A first guess at the header bar's height, used only to pick the window's
/// initial size so the *content* comes out at the requested resolution. The
/// real height is read back from the widget tree once there is a layout — see
/// [`HostWindow::content_rect`] — so being a few pixels out here costs a
/// resize at startup, not a wrong canvas forever.
fn header_height_hint() -> i32 {
    47
}

#[cfg(test)]
mod tests {
    #[test]
    fn opaque_claim_stops_at_the_painted_edge() {
        assert_eq!(super::intersect_rects((0, 0, 584, 500), (0, 0, 581, 500)), (0, 0, 581, 500));
        assert_eq!(super::intersect_rects((0, 0, 10, 10), (20, 0, 10, 10)).2, 0);
    }

    use super::*;

    /// A decimal comma reaching the engine is what overlapped the Home tiles
    /// (#122), and on a host with a C locale this passes either way, so it only
    /// means something where the user's locale writes numbers differently.
    #[test]
    fn numbers_and_dates_stay_c_whatever_the_users_locale_says() {
        adopt_user_locale_for_gtk();
        for category in [libc::LC_NUMERIC, libc::LC_TIME, libc::LC_COLLATE, libc::LC_MONETARY] {
            // SAFETY: a query, with a null locale name, whose answer is read at once.
            let name = unsafe { std::ffi::CStr::from_ptr(libc::setlocale(category, std::ptr::null())) };
            assert_eq!(name, c"C");
        }
        // SAFETY: a NUL-terminated literal, and a null end pointer is allowed.
        assert_eq!(unsafe { libc::strtod(c"1.5".as_ptr(), std::ptr::null_mut()) }, 1.5);
    }

    /// The header bar is what makes the two coordinate spaces differ, so the
    /// numbers here are a real layout: a 1280x720 surface whose content starts
    /// 47px down, and an editor the engine placed 10px into that content.
    fn layout() -> ((i32, i32), (i32, i32, i32, i32), (i32, i32, i32, i32)) {
        ((1280, 720), (0, 47, 1280, 673), (332, 10, 592, 36))
    }

    /// fontconfig's weight scale is not Pango's, and the conversion is where
    /// that gets got wrong: Regular is 80 to fontconfig and 400 to Pango, Bold
    /// 200 and 700. Every number below is one `FcWeightToOpenType` produced
    /// from a font Roblox actually ships, read with `FcFreeTypeQuery` on
    /// 2026-08-27, so this asserts on the real inputs rather than on a ladder.
    #[test]
    fn shipped_weights_reach_the_pango_face_they_name() {
        use gtk::pango::Weight;
        // BuilderSans-Regular.otf, Arimo-Regular.ttf and 36 others.
        assert_eq!(pango_weight(400), Weight::Normal);
        // BuilderSans-Medium.otf, Montserrat-Medium.ttf.
        assert_eq!(pango_weight(500), Weight::Medium);
        // SourceSansPro-Semibold.ttf.
        assert_eq!(pango_weight(600), Weight::Semibold);
        // BuilderSans-Bold.otf, Arimo-Bold.ttf, ComicNeue-Angular-Bold.ttf.
        assert_eq!(pango_weight(700), Weight::Bold);
        // BuilderSans-ExtraBold.otf and Montserrat-Black.ttf, both of which
        // fontconfig reads as 210 and converts to 900 -- so ExtraBold arrives
        // as Heavy, which is the face that exists rather than the name.
        assert_eq!(pango_weight(900), Weight::Heavy);
    }

    /// A weight fontconfig failed to report must not become Thin. It arrives
    /// as 400 from `query_face`, and 400 has to be Normal for that fallback to
    /// mean anything.
    #[test]
    fn an_unknown_weight_falls_back_to_normal_not_thin() {
        assert_eq!(pango_weight(400), gtk::pango::Weight::Normal);
        assert_ne!(pango_weight(400), gtk::pango::Weight::Thin);
    }

    /// `TextXAlignment` ordinals are `Left=0, Right=1, Center=2`; see
    /// [`gtk_xalign`]. This only checks the match arms, so the ordinals themselves
    /// rest on Roblox's reference.
    #[test]
    fn xalign_maps_every_ordinal_and_defaults_left() {
        assert_eq!(gtk_xalign(0), 0.0, "Left, the only value ever measured");
        assert_eq!(gtk_xalign(1), 1.0, "Right");
        assert_eq!(gtk_xalign(2), 0.5, "Center");
        // A build that renumbers the enum, or a slot this project has the
        // wrong one for, must draw left rather than somewhere arbitrary.
        assert_eq!(gtk_xalign(99), 0.0);
    }

    /// [`gtk_justification`] must agree with [`gtk_xalign`] ordinal-for-ordinal
    /// -- a box that draws its single-line editor flush right must draw its
    /// multi-line one the same way, and the two mappings living in separate
    /// functions (`gtk::Text` and `gtk::TextView` share no alignment API) is
    /// exactly how they could drift apart silently if only one were fixed.
    #[test]
    fn justification_maps_every_ordinal_and_defaults_left() {
        assert_eq!(gtk_justification(0), gtk::Justification::Left);
        assert_eq!(gtk_justification(1), gtk::Justification::Right);
        assert_eq!(gtk_justification(2), gtk::Justification::Center);
        assert_eq!(gtk_justification(99), gtk::Justification::Left);
    }

    /// `vertical_placement`'s `Center` arm is the load-bearing one: it is the
    /// only value ever measured, and it must return `y`/`h` byte-identical to
    /// what was passed in, because that is what made the 2026-08-30 caret
    /// measurement in docs/analysis/log-text-entry.md come out within 0.5px with no code here at
    /// all. `Top` and `Bottom` are asserted against the arithmetic only --
    /// UNVERIFIED against a real box, as the function's own doc says.
    /// **A window with no size must claim nothing opaque, not everything.**
    ///
    /// This returned the whole surface until 2026-09-06, and the surface
    /// carries the CSD shadow -- so an unsized moment told the compositor not
    /// to repaint behind the shadow, and the window came back square-cornered
    /// and flat until something made GDK recompute. `GtkWindow::width` reads
    /// zero while the window is unmapped, which is how a minimise reaches it.
    #[test]
    fn an_unsized_window_claims_nothing_opaque_rather_than_its_own_shadow() {
        assert_eq!(opaque_bounds(0, 0, 1636, 911, 20.0, 20.0), None);
        assert_eq!(opaque_bounds(1596, 0, 1636, 911, 20.0, 20.0), None);
        assert_eq!(opaque_bounds(0, 871, 1636, 911, 20.0, 20.0), None);
        assert_eq!(opaque_bounds(-1, -1, 1636, 911, 20.0, 20.0), None);
    }

    /// The measured floating case: surface 1636x911, window 1596x871, twenty
    /// pixels of shadow on each side. The region is the window, offset by the
    /// surface transform, so the shadow stays outside it.
    #[test]
    fn the_opaque_region_is_the_window_and_excludes_the_shadow() {
        assert_eq!(
            opaque_bounds(1596, 871, 1636, 911, 20.0, 20.0),
            Some((20, 20, 1596, 871)),
            "the shadow must not be inside the opaque region"
        );
    }

    /// The corner squares must be outside the opaque region, or the compositor
    /// skips blending pixels GTK left transparent and they come out black.
    #[test]
    fn the_rounded_corners_are_left_out_of_the_opaque_region() {
        let rects = corner_safe_rects(20, 20, 1596, 871, 12);
        assert_eq!(
            rects,
            vec![(32, 20, 1572, 871), (20, 32, 1596, 847)],
            "two bands, each inset by the radius on one axis"
        );

        // Every corner pixel of the window falls outside both bands, and a
        // pixel just inside the radius on both axes falls within one.
        let inside =
            |px: i32, py: i32| rects.iter().any(|(x, y, w, h)| px >= *x && px < x + w && py >= *y && py < y + h);
        for (px, py) in [(20, 20), (1615, 20), (20, 890), (1615, 890)] {
            assert!(!inside(px, py), "corner ({px},{py}) must not be claimed opaque");
        }
        assert!(inside(32, 32), "the first pixel inside the radius is opaque");
        assert!(inside(800, 20), "the top edge between the corners is opaque");
        assert!(inside(20, 400), "the left edge between the corners is opaque");
    }

    /// A window narrower or shorter than two radii claims nothing, rather than
    /// a band of negative width -- the same answer an unsized window gets.
    #[test]
    fn a_window_too_small_to_inset_claims_nothing() {
        assert!(corner_safe_rects(0, 0, 24, 400, 12).is_empty());
        assert!(corner_safe_rects(0, 0, 400, 24, 12).is_empty());
        assert_eq!(corner_safe_rects(0, 0, 400, 400, 0), vec![(0, 0, 400, 400)]);
    }

    #[test]
    fn vertical_placement_centre_is_untouched_top_and_bottom_anchor() {
        assert_eq!(
            vertical_placement(1, 10, 22, 13),
            (10, 22),
            "Centre must pass y/h through unchanged -- this is the measured case"
        );
        assert_eq!(vertical_placement(0, 10, 22, 13), (10, 13), "Top anchors the natural height at the box's own top");
        assert_eq!(
            vertical_placement(2, 10, 22, 13),
            (19, 13),
            "Bottom anchors it at the box's own bottom: 10 + (22 - 13)"
        );
        // An unrecognised ordinal must be as inert as Centre, not stretch or
        // shrink the widget to something nobody asked for.
        assert_eq!(vertical_placement(99, 10, 22, 13), (10, 22));
    }

    /// **A multi-line box gets the whole rectangle, whatever it aligns to --**
    /// but through [`HostWindow::editor_multiline`] and its scrolled window
    /// now, not through `vertical_placement`, which no longer has a multiline
    /// branch at all. This is the replacement for the test that used to be
    /// here (`vertical_placement_leaves_a_multiline_box_its_full_height`): the
    /// case it asserted -- a `Top`-aligned box keeping its full height rather
    /// than being shrunk to one line -- is no longer `vertical_placement`'s
    /// problem, because a box `TextOverlay::multiline` is true for never calls
    /// it. `editor_multiline_fills_its_whole_box` below is the equivalent
    /// assertion for the function that replaced it.
    #[test]
    fn editor_multiline_fills_its_whole_box() {
        for align in [0, 1, 2, 99] {
            assert_eq!(
                multiline_placement(10, 88),
                (10, 88),
                "yAlignment {align} is not consulted -- a multi-line box always fills its rectangle"
            );
        }
        // And the single-line function it replaced for this box is unchanged.
        assert_eq!(vertical_placement(0, 10, 88, 13), (10, 13));
    }

    /// A natural height taller than the box (a font too big for its own line
    /// box, which is exactly what `fromRbxFontRatio` exists to prevent but
    /// should not be trusted blindly) must clamp to the box rather than draw
    /// outside it or invert the `Bottom` offset into a negative height.
    #[test]
    fn vertical_placement_clamps_a_natural_height_taller_than_the_box() {
        assert_eq!(vertical_placement(0, 10, 22, 40), (10, 22));
        assert_eq!(vertical_placement(2, 10, 22, 40), (10, 22));
    }

    /// **While a dialog is up the whole window is ours to click.**
    ///
    /// The `AdwDialog` is drawn inside this toplevel and centred over the
    /// canvas, so with the ordinary cut-out its buttons sit in the rectangle
    /// that belongs to the engine and every click on them misses GTK. This is
    /// the assertion that "I cant click on the webview's items" is fixed.
    #[test]
    fn a_dialog_takes_the_whole_window_rather_than_a_hole() {
        let (surface, content, editor) = layout();
        let region = input_region(surface, content, Some(editor), true);
        let (cx, cy, cw, ch) = content;
        // The middle of the canvas, which is where a centred dialog's buttons
        // land, and which is emphatically not clickable without this.
        assert!(region.contains_point(cx + cw / 2, cy + ch / 2));
        assert!(region.contains_point(cx, cy));
        assert!(region.contains_point(1, 1), "the chrome stays ours too");
    }

    /// And the moment it closes, the canvas goes back to the engine.
    ///
    /// The failure this catches is a modal that leaves the region claimed:
    /// every click afterwards would be swallowed by GTK and the game would
    /// stop responding to the mouse entirely, which is far worse than the bug
    /// being fixed and would look nothing like it.
    #[test]
    fn closing_a_dialog_gives_the_canvas_back() {
        let (surface, content, editor) = layout();
        let region = input_region(surface, content, Some(editor), false);
        let (cx, cy, cw, ch) = content;
        assert!(!region.contains_point(cx + cw / 2, cy + ch / 2));
    }

    #[test]
    fn a_toplevel_pointer_lock_keeps_the_raised_canvas_in_the_input_region() {
        assert!(!claims_whole_window(false, false, false));
        assert!(claims_whole_window(false, true, false));
        assert!(!claims_whole_window(false, true, true));
        assert!(claims_whole_window(true, false, true));
        assert!(claims_whole_window(true, true, true));
    }

    #[test]
    fn the_box_colour_reaches_the_multiline_widget_itself() {
        // A `GtkTextView` draws its text in its own node's colour, so a rule
        // that names only the `text` child leaves the theme's colour on it --
        // near-black under a light theme, on a dark game.
        let sheet = editor_colour_sheet("#d5d5dd");
        let selectors = sheet.split('{').next().unwrap();
        let named: Vec<&str> = selectors.split(',').map(str::trim).collect();
        for want in [".cordial-editor", ".cordial-editor-multiline", ".cordial-editor-multiline text"] {
            assert!(named.contains(&want), "{want} must be coloured, selectors were {named:?}");
        }
        assert!(sheet.contains("color: #d5d5dd;") && sheet.contains("caret-color: #d5d5dd;"));
    }

    #[test]
    fn the_canvas_is_not_ours_to_click() {
        let (surface, content, _) = layout();
        let r = input_region(surface, content, None, false);
        assert!(r.contains_point(10, 10), "the header bar still takes input");
        assert!(!r.contains_point(640, 400), "the canvas does not");
    }

    #[test]
    fn the_editor_is_clickable_where_it_is_drawn() {
        // The regression test for the coordinate-space bug. The editor draws at
        // content-relative (332, 10), which on screen is (332, 57). Before the
        // fix the hole was punched at (332, 10) -- inside the header bar -- and
        // every click on the visible field went past it to the engine.
        let (surface, content, editor) = layout();
        let (cx, cy, _, _) = content;
        let (ex, ey, ew, eh) = editor;
        let r = input_region(surface, content, Some(editor), false);

        for (dx, dy, what) in [(1, 1, "top left"), (ew / 2, eh / 2, "middle"), (ew - 2, eh - 2, "bottom right")] {
            assert!(
                r.contains_point(cx + ex + dx, cy + ey + dy),
                "the {what} of the editor must be clickable, at surface ({}, {})",
                cx + ex + dx,
                cy + ey + dy
            );
        }
        // **Why the bug was silent, in one assertion.** The unoffset position
        // is `(332, 10)`, which is inside the header bar -- and the header bar
        // is *supposed* to take input, so unioning the editor there changed
        // nothing observable, while the field itself stayed subtracted. There
        // was no wrong-looking region to notice: just a rectangle added where
        // one already was, and a field that quietly did not respond.
        assert!(
            r.contains_point(ex + 2, ey + 2),
            "the unoffset position is header bar, which is why adding it there was a no-op"
        );
        assert!(!r.contains_point(cx + ex - 4, cy + ey + eh / 2), "just left of the editor is canvas");
        assert!(!r.contains_point(cx + ex + ew + 4, cy + ey + eh / 2), "just right of it is canvas");
    }

    #[test]
    fn a_surface_smaller_than_its_content_still_covers_the_canvas() {
        // A configure can leave the surface briefly behind the allocation. A
        // region that stopped at the stale width would clip the subtraction and
        // leave part of the canvas taking input.
        let (_, content, _) = layout();
        let r = input_region((320, 200), content, None, false);
        assert!(!r.contains_point(1200, 700), "still excluded, not merely off the end");
        assert!(r.contains_point(10, 10));
    }

    #[test]
    fn app_id_matches_the_desktop_entry() {
        // Moved here from `cordial-runtime`'s Wayland backend, which used to
        // set the app_id itself through `xdg_toplevel.set_app_id`. GTK owns
        // the toplevel now, so this constant is what reaches the wire, and the
        // test has to live beside it or it pins nothing. ADR-009 is why the
        // two must agree.
        let desktop = include_str!("../../../packaging/io.github.luohoa97.Cordial.desktop");
        let declared = desktop
            .lines()
            .find_map(|l| l.strip_prefix("StartupWMClass="))
            .expect("desktop entry declares StartupWMClass");
        assert_eq!(declared.trim(), APP_ID);
    }

    #[test]
    fn the_webkit_id_is_a_valid_application_id_and_is_the_flatpaks() {
        // WebKit only trusts an id GLib calls valid, and inside the Flatpak the
        // portal only accepts a11y names prefixed by the app id in
        // `/.flatpak-info`. `Cordial` fails the first, which is the bug.
        assert!(!libadwaita::gio::Application::id_is_valid(APP_ID));
        assert!(libadwaita::gio::Application::id_is_valid(WEBKIT_APP_ID));
        let manifest = include_str!("../../../packaging/io.github.luohoa97.Cordial.yml");
        assert!(manifest.contains(&format!("app-id: {WEBKIT_APP_ID}")));
    }

    #[test]
    fn the_title_does_not_name_a_graphics_backend() {
        // It used to say "(OpenGL ES)" and the engine renders through Vulkan,
        // measured over three runs. A title bar that reports the wrong backend
        // is worse than one that reports none, and this is here so that a
        // future suffix has to be justified rather than pasted back.
        let t = title();
        // Whichever face today wears -- the version has to follow the name
        // either way, and on two days a year the name is not "Cordial".
        let name = crate::branding::current().name();
        assert!(t.starts_with(&format!("{name} ")), "{t}");
        for backend in ["OpenGL", "GLES", "Vulkan"] {
            assert!(!t.contains(backend), "{t} names a graphics backend");
        }
    }

    #[test]
    fn a_window_is_clamped_to_the_monitor_it_opens_on() {
        // The reported bug, in numbers: a 3440x1440 monitor with a 1920x1200
        // one beside it, a 5360x1440 union, and a window sized against nothing
        // at all. Whatever is asked for, the result has to fit the screen it
        // lands on, not the sum of the screens.
        let (w, h) = fit_within((5360, 1440), (1920, 1200));
        assert!(w <= 1920 && h <= 1200, "{w}x{h}");
        let (w, h) = fit_within((3440, 1440), (3440, 1440));
        assert!(w <= 3440 && h <= 1440, "{w}x{h}");
    }

    #[test]
    fn a_window_that_already_fits_is_left_exactly_as_asked() {
        // The clamp must not become a resize of every window. 1280x720 plus a
        // header bar is the runtime's default and has to survive untouched, or
        // the engine renders at a resolution nobody asked for.
        assert_eq!(fit_within((1280, 767), (3440, 1440)), (1280, 767));
    }

    #[test]
    fn a_monitor_smaller_than_the_allowance_still_yields_a_usable_size() {
        // Subtracting the panel allowance from a tiny monitor would otherwise
        // produce a zero or negative default size, which GTK reads as "no
        // default size" rather than as an error — a silently ignored clamp.
        let (w, h) = fit_within((1280, 767), (64, 48));
        assert!(w > 0 && h > 0, "{w}x{h}");
    }

    /// The rule that keeps the host surface visible to the compositor. With the
    /// header bar up the window is already partly uncovered by the engine's
    /// subsurface, so it needs nothing; the moment there is no bar -- fullscreen,
    /// or Title bar set to Hidden -- one pixel must stay uncovered, or sway sends
    /// the surface no frame callback at all and the editor never appears.
    #[test]
    fn the_host_surface_keeps_one_pixel_exactly_when_there_is_no_header_bar() {
        assert_eq!(visibility_anchor_height(true), 0);
        assert_eq!(visibility_anchor_height(false), 1);
    }

    /// Control for the switch the measurement uses: with it off the window goes
    /// back to being fully covered, which is the behaviour under test.
    #[test]
    fn the_control_switch_removes_the_pixel_in_every_state() {
        // `set_var` is process-wide; every other test here leaves this one alone.
        std::env::set_var("CORDIAL_VISIBILITY_ANCHOR", "off");
        let off = (anchor_height(true), anchor_height(false));
        std::env::remove_var("CORDIAL_VISIBILITY_ANCHOR");
        let on = (anchor_height(true), anchor_height(false));
        assert_eq!(off, (0, 0));
        assert_eq!(on, (0, 1));
    }

    #[test]
    fn gtk_inspector_is_disabled_unless_explicitly_requested() {
        assert!(should_disable_gtk_inspector(None));
        assert!(should_disable_gtk_inspector(Some("")));
        assert!(should_disable_gtk_inspector(Some("0")));
        assert!(!should_disable_gtk_inspector(Some("1")));
    }

    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn enable_debugging_signal_is_suppressed_by_default() {
        adw::init().unwrap();
        let window = adw::Window::new();
        disable_gtk_inspector(&window);
        let before = gtk::Window::list_toplevels().len();
        let _ = window.emit_enable_debugging(true);
        assert_eq!(
            gtk::Window::list_toplevels().len(),
            before,
            "GTK Inspector or prompt dialog must not open on enable-debugging"
        );
    }
}
