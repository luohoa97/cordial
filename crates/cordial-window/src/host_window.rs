//! The one window Cordial has: an `AdwWindow` carrying an `AdwToolbarView`, a
//! header bar and a content slot.
//!
//! [ADR-002](../../../docs/adr/ADR-002-core-shell-and-ui-handoff.md) gives core
//! a shell, and [ADR-011](../../../docs/adr/ADR-011-wayland-and-libadwaita.md)
//! makes it the same window as the engine's host: the shell fills the content
//! slot with the landing page, `cordial-runtime` with the engine's Wayland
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
    matches!(allow_env.map(str::trim), None | Some("" | "0" | "false" | "off" | "no"))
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

/// The `xdg_toplevel` app_id, and X11's `WM_CLASS`. Must match `StartupWMClass`
/// in `packaging/io.github.luohoa97.Cordial.desktop` (ADR-009): shells and capture
/// tools find the desktop entry by it, and drift shows only as a missing icon.
/// Pinned by `tests::app_id_matches_the_desktop_entry`.
pub const APP_ID: &str = "Cordial";

/// The id WebKit and the desktop portals know this program by, not [`APP_ID`].
///
/// Without it `cordial-run`, which has no `GApplication`, gets a hashed name from
/// WebKit, and inside the Flatpak opening any web window ends the client with
/// `Invalid sandbox a11y own name`. A bare default `GApplication` supplies the id
/// without changing the window's app_id (ADR-009). It is never registered,
/// because the shell owns this bus name.
const WEBKIT_APP_ID: &str = "io.github.luohoa97.Cordial";

/// Give WebKit an application id. `applicationID()` is computed once per process,
/// so this must run before the first `WebKitWebView`. The application is leaked,
/// because `g_application_set_default` holds no reference.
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

/// The smallest monitor: Wayland does not say which output a toplevel is mapped
/// on until after, so the default size has to fit any of them.
///
/// Do not add a second `set_default_size` after mapping: the subsurface position,
/// pointer coordinates and IME rectangle come from this window's geometry
/// (`docs/analysis/log-window-graphics.md`).
fn smallest_monitor() -> Option<(i32, i32)> {
    monitor_geometries().into_iter().min_by_key(|(w, h)| (*w as i64) * (*h as i64))
}

/// Bring GTK up for a process that is hosting the engine's Wayland surface.
///
/// The backend must be Wayland, since the engine's surface can only be a
/// subsurface of one. **Both the call and `GDK_BACKEND` are needed:** with
/// `GDK_BACKEND=x11` exported the call alone leaves GTK with no display and only
/// `Failed to initialize GTK`. The variable is written only when set to something
/// else, because the engine's threads are already running.
///
/// `glib::set_prgname` supplies [`APP_ID`] to a window with no `GApplication`.
pub fn init_wayland() -> Result<(), String> {
    // See `adopt_user_locale_for_gtk`: GTK would otherwise put the user's
    // decimal separator back, with the engine already running.
    gtk::disable_setlocale();
    if std::env::var("GDK_BACKEND").is_ok_and(|v| v != "wayland") {
        // SAFETY: `g_setenv` is not thread-safe against a concurrent `getenv`.
        // This runs before any GTK or GDK call, and nothing in `libroblox.so`
        // reads the variable.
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
/// `libroblox.so` expects bionic's C locale and formats numbers through glibc, so
/// a decimal comma overlapped the Home page's tiles (#122,
/// `docs/analysis/log-startup.md`).
///
/// Call once from `cordial-run`'s `main`, **before the engine has a thread**,
/// because `setlocale` is not thread-safe. The GTK entry points disable their own
/// `setlocale`, which would override this. `LC_CTYPE` and `LC_MESSAGES` by name,
/// not `LC_ALL`: the engine imports `strftime`, so `LC_TIME` must stay C.
pub fn adopt_user_locale_for_gtk() {
    // SAFETY: both strings are NUL-terminated literals, and per the doc above
    // this runs before any other thread exists.
    unsafe {
        libc::setlocale(libc::LC_CTYPE, c"".as_ptr());
        libc::setlocale(libc::LC_MESSAGES, c"".as_ptr());
    }
}

/// Let libwayland's fatal messages reach the terminal. GTK4 logs them at debug
/// level, which is dropped, so a protocol error shows only `Error 71` before
/// `_exit(1)`. The substring test catches `wl_display.error` and `has no event
/// <n>`, an opcode outside `cordial_runtime::android::wayland`'s hand-written
/// tables (`docs/analysis/log-window-graphics.md`).
fn unmute_waylands_own_errors() {
    glib::log_set_handler(Some("Gdk"), glib::LogLevels::LEVEL_DEBUG, false, false, |_domain, _level, message| {
        if message.contains(": error ") || message.contains("has no event") {
            tracing::warn!(target: "wayland", "{message}");
        }
    });
}

/// A rectangle as `(x, y, width, height)`.
type Rect = (i32, i32, i32, i32);

/// Where the editors report the text and the caret, once the runtime has installed a callback.
type ChangedSink = std::rc::Rc<std::cell::RefCell<Option<Box<dyn Fn(&str, i32)>>>>;

/// The same for Enter in the single-line editor.
type ActivatedSink = std::rc::Rc<std::cell::RefCell<Option<Box<dyn Fn()>>>>;

/// The bare `gtk::Text` for a one-line box, hidden until a box takes focus.
fn single_line_editor(
    seeding: &std::rc::Rc<std::cell::Cell<bool>>,
    changed: &ChangedSink,
    activated: &ActivatedSink,
) -> gtk::Text {
    let editor = gtk::Text::new();
    editor.set_visible(false);
    editor.add_css_class("cordial-editor");
    // The engine has already drawn the box; the editor supplies only the text
    // and the caret. `gtk::Text` draws no frame (there is deliberately no
    // `set_has_frame`), and CSS turns off the background and padding.
    editor.set_overflow(gtk::Overflow::Hidden);
    // **No pointer over a focused box.** Roblox draws its own cursor into the
    // frame, and the editor's rectangle is unioned into the parent's input region,
    // so GDK owns the pointer there and would otherwise show a system cursor.
    // `canvas_cursor` is `none`.
    editor.set_cursor_from_name(canvas_cursor());

    {
        let sink = activated.clone();
        editor.connect_activate(move |_| {
            if let Some(cb) = sink.borrow().as_ref() {
                cb();
            }
        });
    }
    {
        // One closure for both signals: `syncTextboxTextAndCursorPosition2`
        // takes text and caret together, and two handlers would send the engine
        // a caret for text it had not been told about.
        let seeding = seeding.clone();
        let sink = changed.clone();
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
    editor
}

/// The `gtk::TextView` for a box with `MultiLine`, the scroller it sits in and
/// the tag that carries its font.
fn multiline_editor(
    seeding: &std::rc::Rc<std::cell::Cell<bool>>,
    changed: &ChangedSink,
) -> (gtk::TextView, gtk::ScrolledWindow, gtk::TextTag) {
    // The multi-line editor: a `gtk::TextView` in a `gtk::ScrolledWindow`,
    // with the same cursor and CSS reasoning as `editor` above.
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

    // One tag, restyled in place, carries the font: see
    // [`HostWindow::editor_multiline_tag`].
    let editor_multiline_tag = gtk::TextTag::new(Some("cordial-editor-style"));
    let multiline_buffer = editor_multiline.buffer();
    multiline_buffer.tag_table().add(&editor_multiline_tag);

    {
        // Same shape as `editor`'s notify closure above: text and caret
        // are one fact to the engine, so both signals feed one sink.
        let seeding = seeding.clone();
        let sink = changed.clone();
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
        // Retag the whole buffer on every change, because a tag does not
        // extend to text typed at its edges. On `changed`: `insert-text`
        // runs before the edit and would miss the new text.
        let tag = editor_multiline_tag.clone();
        multiline_buffer.connect_changed(move |buf| {
            let (start, end) = buf.bounds();
            buf.apply_tag(&tag, &start, &end);
        });
    }
    (editor_multiline, editor_multiline_scroll, editor_multiline_tag)
}

/// GTK lays out and paints a new size inside `pump`, so a region rewritten after
/// that waits a frame, and a shrinking window claims the old size and shows black
/// beside the header (#266). This runs after GTK's own allocation handler. Only
/// for a shrink: while growing the late claim is the safe one, and Mutter under
/// load has shown a newer size before its buffer.
fn claim_shrinks_at_once(
    window: &gtk::Window,
    toolbar: &adw::ToolbarView,
    canvas_rect: &std::rc::Rc<std::cell::Cell<Option<Rect>>>,
    opaque_unsized: &std::rc::Rc<std::cell::Cell<bool>>,
) {
    let (toolbar, canvas_rect, opaque_unsized) = (toolbar.clone(), canvas_rect.clone(), opaque_unsized.clone());
    window.connect_realize(move |window| {
        let Some(surface) = window.surface() else { return };
        let (window, toolbar) = (window.downgrade(), toolbar.downgrade());
        let (canvas_rect, opaque_unsized) = (canvas_rect.clone(), opaque_unsized.clone());
        let last = std::cell::Cell::new((0, 0));
        surface.connect_layout(move |surface, width, height| {
            let (w, h) = last.replace((width, height));
            if width >= w && height >= h {
                return;
            }
            let (Some(window), Some(toolbar)) = (window.upgrade(), toolbar.upgrade()) else { return };
            let region = HostWindow::opaque_region(&window, &toolbar, canvas_rect.get(), &opaque_unsized);
            HostWindow::write_opaque_region(surface, region);
        });
    });
}

/// A built, not-yet-presented shell window.
///
/// Holds GTK objects that only the thread which ran [`init_wayland`] may touch.
/// Nothing here is `Send`/`Sync` and it must not be made so.
pub struct HostWindow {
    /// An `adw::Window` when Cordial draws the bar, a plain `gtk::Window` when
    /// the compositor does -- see [`compositor_draws_the_bar`].
    window: gtk::Window,
    /// Whether the compositor draws this window's title bar (ADR-074).
    server_side: bool,
    /// ADR-056's strip. See [`install_visibility_anchor`].
    anchor: gtk::Box,
    /// Whether the strip lies under the engine's surface, which is shortened to
    /// uncover it ([`row_on_demand`]), and not beside it.
    row_on_demand: bool,
    /// See [`watch_painting`].
    painting: std::rc::Rc<std::cell::Cell<Painting>>,
    header: adw::HeaderBar,
    toolbar: adw::ToolbarView,
    /// The widget the content occupies. Its allocation — not the window's — is
    /// what the engine's subsurface is sized and positioned from, so that the
    /// header bar's height never has to be assumed anywhere.
    content: gtk::Widget,
    text_layer: gtk::Fixed,
    /// A real editable GTK widget, so selection, click-to-position and a blinking
    /// caret come free. `gtk::Text` is the bare widget inside `GtkEntry`, without
    /// frame or background, which suits sitting invisibly on a box Roblox drew.
    editor: gtk::Text,
    /// Font size and colours for the current box. Reloaded when a box takes
    /// focus rather than styled per keystroke -- see [`HostWindow::set_text_overlay`].
    editor_css: gtk::CssProvider,
    /// The title-bar preference in force. Shared and mutable because it changes while
    /// the window is up (ADR-044) and the fullscreen handler must see the current one.
    title_bar: std::rc::Rc<std::cell::Cell<crate::title_bar::TitleBar>>,
    /// Holds [`COMPACT_SHEET`] when the bar is compact and nothing otherwise.
    compact_css: gtk::CssProvider,
    /// Where the editor is in surface coordinates, so the input-region punch
    /// can hand that one rectangle back to GTK. `None` when nothing is focused.
    editor_rect: std::cell::Cell<Option<Rect>>,
    /// Set while Cordial is seeding the widget from the engine's text, so the
    /// change signal does not echo Cordial's own write straight back at it.
    editor_seeding: std::rc::Rc<std::cell::Cell<bool>>,
    /// What to tell when the user edits. Installed by the runtime, which owns
    /// the push to `syncTextboxTextAndCursorPosition2`.
    editor_changed: ChangedSink,
    /// Called when Enter is pressed in the single-line editor, GTK's
    /// `activate`. Absent on the multi-line one on purpose: Enter there is a
    /// newline in the text, not an action. See [`Self::connect_editor_activate`].
    editor_activated: ActivatedSink,
    /// The font family the engine draws with, once the runtime has found it in
    /// the APK. `None` until then, and `None` for ever if it is not there --
    /// see [`HostWindow::set_editor_font_family`].
    editor_font_family: std::cell::RefCell<Option<String>>,
    /// The editor for a `TextBox` with `MultiLine` true, which `gtk::Text` cannot
    /// hold. [`Self::editor_multiline_scroll`] is what sits in [`Self::text_layer`],
    /// so overflow scrolls inside the box. Only one editor is visible at a time
    /// ([`Self::set_text_overlay`]), and [`Self::editor_active_multiline`] records
    /// which, for devctl to route to.
    editor_multiline: gtk::TextView,
    /// The scrollable container [`Self::editor_multiline`] sits in, and the
    /// widget [`Self::text_layer`] actually places and sizes. See
    /// [`Self::editor_multiline`].
    editor_multiline_scroll: gtk::ScrolledWindow,
    /// Separate from [`Self::editor_seeding`]: a stray signal from the hidden widget
    /// would race a shared flag.
    editor_multiline_seeding: std::rc::Rc<std::cell::Cell<bool>>,
    /// The box's font, weight, style and size as one tag, reapplied across the whole
    /// buffer on every change (the `connect_changed` handler in [`Self::new`]):
    /// `gtk::TextView` has no counterpart to `gtk::Text::set_attributes`.
    editor_multiline_tag: gtk::TextTag,
    /// Which of `editor`/`editor_multiline` [`Self::set_text_overlay`] last
    /// showed. `false` (and no editor visible) once a box has blurred.
    editor_active_multiline: std::cell::Cell<bool>,
    /// Whether the canvas is currently lowered. Remembered for the CSS class;
    /// the input region no longer depends on it, see [`HostWindow::set_canvas_cutout`].
    canvas_see_through: std::cell::Cell<bool>,
    /// So the "no window size" line is printed once per episode rather than
    /// every pump. See [`HostWindow::refresh_opaque_region`].
    opaque_unsized: std::rc::Rc<std::cell::Cell<bool>>,
    /// Window and surface sizes the regions were last written for, so a resize
    /// that leaves the canvas alone still rewrites them. See
    /// [`cordial_window_policy::region_sizes_changed`].
    region_sizes: std::cell::Cell<Option<cordial_window_policy::RegionSizes>>,
    /// When the sizes above last changed, until the regions are rewritten once
    /// more after it has gone quiet.
    resized_at: std::cell::Cell<Option<Instant>>,
    /// The canvas rectangle last given to [`HostWindow::set_canvas_cutout`], so the
    /// input region can be rebuilt when only the editor moves.
    canvas_rect: std::rc::Rc<std::cell::Cell<Option<Rect>>>,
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
    /// The bar under the game that [`HostWindow::set_notice`] last put up.
    notice: std::cell::RefCell<Option<adw::Banner>>,
}

/// How long a notice stays up by itself: time to read it and use it, but not a
/// strip off the game for the whole session.
const NOTICE_TIME: Duration = Duration::from_secs(60);

/// Geometry and surface key cached by [`HostWindow::set_canvas_cutout`] so
/// identical per-tick syncs do not rebuild the opaque region. The input region
/// is deliberately not covered by it; see that function.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CutoutKey {
    canvas: Rect,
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
    /// Device pixels like `x`/`y`, except that the runtime may already have multiplied
    /// the engine's number by the font's `fromRbxFontRatio` (see
    /// `android::editor_font`).
    pub font_size: f32,
    pub text_color: u32,
    pub password: bool,
    /// The family this box is drawn in, resolved from the APK's font table. Per box
    /// because a game restyles individual TextBoxes. `None` falls back to the family
    /// [`HostWindow::set_editor_font_family`] installed.
    pub font_family: Option<&'a str>,
    /// OpenType weight (400 regular, 700 bold), meaningful only with `font_family`.
    /// Without it Medium, Bold and ExtraBold collapse into Regular.
    pub font_weight: i32,
    pub font_italic: bool,
    /// True when the engine gave no geometry and Cordial placed the editor
    /// itself. Such an editor is not sitting on the box, so it has to carry its
    /// own chrome to be legible -- see the CSS class below.
    pub fallback: bool,
    /// Roblox's `Enum.TextXAlignment`: `Left` = 0, `Right` = 1, `Center` = 2, as
    /// `CordialTextBoxInfo::x_alignment` carries it. See [`gtk_xalign`].
    pub x_alignment: i32,
    /// Roblox's `Enum.TextYAlignment`: `Top` = 0, `Center` = 1, `Bottom` = 2.
    /// `gtk::Text` has no such property, so [`vertical_placement`] resizes it.
    pub y_alignment: i32,
    /// Roblox's `TextBox.MultiLine`. `true` uses [`HostWindow::editor_multiline`]
    /// instead of [`HostWindow::editor`].
    pub multiline: bool,
    /// Roblox's `TextBox.TextWrapped`. Only the multi-line editor consults it.
    pub text_wrapped: bool,
}

/// GTK's alignment fraction for Roblox's `xAlignment`. **The ordinals are
/// `Left=0, Right=1, Center=2`**, not alphabetical (Roblox's published
/// `TextXAlignment`). Which slot carries it comes from mocktail's
/// `NativeTextBoxInfo` constructor order (`src/jnivm/jnivm.cc`, Apache-2.0).
fn gtk_xalign(x_alignment: i32) -> f32 {
    match x_alignment {
        1 => 1.0,
        2 => 0.5,
        // `0` (Left) and anything this build has never seen: Roblox's own
        // default, and the one value this project has actually observed.
        _ => 0.0,
    }
}

/// [`gtk_xalign`] for [`HostWindow::editor_multiline`], since `gtk::TextView` has
/// only `set_justification`. Same ordinals; change both together.
fn gtk_justification(x_alignment: i32) -> gtk::Justification {
    match x_alignment {
        1 => gtk::Justification::Right,
        2 => gtk::Justification::Center,
        _ => gtk::Justification::Left,
    }
}

/// The rectangle an opaque region should cover, or `None` without a usable size.
/// It is the window's, not the GTK surface's, which includes the decoration
/// shadow: an opaque shadow drags a stale halo and loses the rounded corners.
fn opaque_bounds(window_w: i32, window_h: i32, _surface_w: i32, _surface_h: i32, dx: f64, dy: f64) -> Option<Rect> {
    if window_w <= 0 || window_h <= 0 {
        return None;
    }
    Some((dx.round() as i32, dy.round() as i32, window_w, window_h))
}

/// The overlap of two `(x, y, w, h)` rectangles, zero-sized when disjoint.
fn intersect_rects(a: Rect, b: Rect) -> Rect {
    let x = a.0.max(b.0);
    let y = a.1.max(b.1);
    let right = (a.0 + a.2).min(b.0 + b.2);
    let bottom = (a.1 + a.3).min(b.1 + b.3);
    (x, y, (right - x).max(0), (bottom - y).max(0))
}

/// How long the window's size must stay put before its regions are rewritten
/// a final time.
const RESIZE_SETTLE: Duration = Duration::from_millis(300);

/// The window's corner radius (libadwaita's `$window_radius`; GTK cannot read it
/// back). Too large only costs some blending; too small leaves black corners, so
/// raise it if a theme rounds harder.
const WINDOW_CORNER_RADIUS: i32 = 12;

/// The opaque region's rectangles with the rounded corners left out: GTK draws
/// nothing there, so claiming them opaque paints them black. Two overlapping bands
/// cover all but the corner squares. A window too small to inset claims nothing.
fn corner_safe_rects(x: i32, y: i32, w: i32, h: i32, radius: i32) -> Vec<Rect> {
    if radius <= 0 {
        return vec![(x, y, w, h)];
    }
    if w <= radius * 2 || h <= radius * 2 {
        return Vec::new();
    }
    vec![(x + radius, y, w - radius * 2, h), (x, y + radius, w, h - radius * 2)]
}

/// Where to place the single-line editor vertically, as `(y, height)`.
/// `gtk::Text` centres its line, so `Center` needs nothing; `Top` and `Bottom`
/// shrink it to its natural line height at that edge. Both are `UNVERIFIED` on a
/// live box.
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

/// The multi-line editor always takes the box's whole rectangle; `yAlignment` is
/// not consulted.
fn multiline_placement(box_y: i32, box_h: i32) -> (i32, i32) {
    (box_y, box_h)
}

/// The stylesheet giving the focused box's colour to both editors.
///
/// **A `GtkTextView` takes its colour from its own node, not only the `text`
/// child.** Styling the child alone drew the multi-line editor in the theme's
/// colour, black on black over a dark game under a light theme (#86).
fn editor_colour_sheet(rgb: &str) -> String {
    format!(
        ".cordial-editor, .cordial-editor-multiline, .cordial-editor-multiline text \
         {{ color: {rgb}; caret-color: {rgb}; }}"
    )
}

/// Pango's `Weight` for an OpenType weight number, rounding down. A match, because
/// `Weight::__Unknown` is `doc(hidden)`.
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

/// The cursor over the engine's canvas and the editor on it. `"none"` draws
/// nothing, for a surface Roblox paints its own pointer into; `None` would inherit
/// the window's cursor. `CORDIAL_SHOW_CURSOR=1` restores the host's.
fn canvas_cursor() -> Option<&'static str> {
    if std::env::var_os("CORDIAL_SHOW_CURSOR").is_some() {
        None
    } else {
        Some("none")
    }
}

/// The compact header bar, in its own provider so the preference can change while
/// the window is up (ADR-044). 30 px is a 24 px button with 3 px all round; much
/// under that the controls are clipped or crowd the edge. Default stays the
/// platform's.
const COMPACT_SHEET: &str = " .cordial-engine-host headerbar { min-height: 30px; } \
                 .cordial-engine-host headerbar windowhandle > box { padding: 3px; } \
                 .cordial-engine-host headerbar windowcontrols button { \
                     min-width: 24px; min-height: 24px; padding: 0; margin: 0; \
                 }";

impl HostWindow {
    /// Build the window with an empty canvas in the content slot. `width`/`height`
    /// are the *content* size: the header bar is added on top.
    pub fn with_canvas(title: &str, width: i32, height: i32) -> Self {
        let title_bar = crate::title_bar::TitleBar::from_env();
        // With no header bar the window carries the visibility anchor instead,
        // so the content still comes out the size the caller asked for.
        // Not when it starts Hidden: with no bar to draw, all a plain window
        // would do is lose the resize edges an `adw::Window` brings along.
        let server_side = title_bar != crate::title_bar::TitleBar::Hidden && compositor_draws_the_bar();
        let chrome_height = if reveals_own_bar(server_side, title_bar, false) {
            header_height_hint()
        } else if can_uncover_the_row() {
            0
        } else {
            anchor_height(kwin_shows_its_bar(server_side, title_bar.revealed(false), false))
        };
        // A `GtkDrawingArea` with no draw function paints nothing, so the themed
        // window background shows through, as ADR-011 asks behind the canvas.
        let canvas = gtk::DrawingArea::new();
        canvas.set_hexpand(true);
        canvas.set_vexpand(true);
        // **This does nothing over the engine.** The canvas is punched out of
        // the input region, so GDK never sees the pointer there: what hides it is
        // `hide_pointer` in `wayland::pointer::pointer_enter`, which must stay.
        // This covers only the moments GDK does own the pointer here, such as
        // before the engine's subsurface exists.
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

        // Hide the header bar while fullscreen, and restore it only if the saved
        // preference does not hide it too. Through `set_reveal_top_bars`: the
        // ToolbarView owns the space, so hiding the header leaves a gap.
        {
            let toolbar_for_fs = host.toolbar.clone();
            let choice = host.title_bar.clone();
            host.window.connect_fullscreened_notify(move |w| {
                reveal_at_once(&toolbar_for_fs, reveals_own_bar(server_side, choice.get(), w.is_fullscreen()));
                // GSK can judge a fullscreen-transition frame undamaged and skip
                // the commit, leaving the bar missing. Redraw from idle.
                let w = w.clone();
                glib::idle_add_local_once(move || w.queue_draw());
            });
        }
        host.window.add_css_class("cordial-engine-host");
        // **The toplevel must not be transparent**: with no engine painting above
        // it, it is a window nobody can see or find. Only the drawing area is, and
        // the see-through class is added just while the engine is lowered.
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
        // The editor's own sheet, reloaded per focused box. Reparsing the main
        // sheet to restyle one widget would restyle the header bar too.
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
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(content));
        let row_on_demand = can_uncover_the_row();
        let anchor = install_visibility_anchor(&toolbar, row_on_demand.then_some(&overlay));
        let text_layer = gtk::Fixed::new();
        // **Off unless an editor is up.** A `GtkFixed` is picked over its whole
        // allocation, so a targetable one would swallow every pointer event.
        text_layer.set_can_target(false);
        text_layer.set_hexpand(true);
        text_layer.set_vexpand(true);

        let editor_seeding = std::rc::Rc::new(std::cell::Cell::new(false));
        let editor_changed: ChangedSink = Default::default();
        let editor_activated: ActivatedSink = Default::default();
        let editor = single_line_editor(&editor_seeding, &editor_changed, &editor_activated);
        let editor_css = gtk::CssProvider::new();
        text_layer.put(&editor, 0.0, 0.0);

        let editor_multiline_seeding = std::rc::Rc::new(std::cell::Cell::new(false));
        let (editor_multiline, editor_multiline_scroll, editor_multiline_tag) =
            multiline_editor(&editor_multiline_seeding, &editor_changed);
        text_layer.put(&editor_multiline_scroll, 0.0, 0.0);

        overlay.add_overlay(&text_layer);
        toolbar.set_content(Some(&overlay));

        // Clamped before the window exists: the compositor does not correct an
        // oversize default, and the far edge ends up off the monitor.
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

        let canvas_rect = std::rc::Rc::new(std::cell::Cell::new(None));
        let opaque_unsized = std::rc::Rc::new(std::cell::Cell::new(false));
        claim_shrinks_at_once(&window, &toolbar, &canvas_rect, &opaque_unsized);
        let painting = watch_painting(&window);

        HostWindow {
            window,
            server_side,
            anchor,
            row_on_demand,
            painting,
            header,
            toolbar,
            content: content.as_ref().clone(),
            text_layer,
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
            opaque_unsized,
            region_sizes: std::cell::Cell::new(None),
            resized_at: std::cell::Cell::new(None),
            canvas_rect,
            last_cutout: std::cell::Cell::new(None),
            dialog_up: std::cell::Cell::new(false),
            canvas_in_input_region: std::cell::Cell::new(false),
            present_probe: std::cell::RefCell::new(None),
            notice: std::cell::RefCell::new(None),
            editor_seeding,
            editor_changed,
            editor_activated,
            editor_font_family: std::cell::RefCell::new(None),
        }
    }

    pub fn window(&self) -> &gtk::Window {
        &self.window
    }

    /// Physical pixels per logical pixel, 1.25 on a 125% output. The surface's scale,
    /// because `gtk_widget_get_scale_factor` rounds 125% up to 2.
    pub fn scale(&self) -> f64 {
        self.window.surface().map_or(1.0, |s| s.scale())
    }

    /// Wait for the compositor to say which output the window is on, and so its
    /// scale. The engine reads its density once, so this has to come first. A window
    /// on a hidden workspace may get no answer, hence the timeout.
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

    /// Name the font family the editor draws with. The runtime can reach the APK and
    /// this window cannot. `None` leaves Pango's default.
    pub fn set_editor_font_family(&self, family: Option<String>) {
        *self.editor_font_family.borrow_mut() = family;
    }

    /// Install a callback for the user's edits; the runtime owns the push to the
    /// engine. Text and caret arrive together, because a caret reported for text the
    /// engine has not seen is past the end of its string.
    pub fn connect_editor_changed<F: Fn(&str, i32) + 'static>(&self, f: F) {
        *self.editor_changed.borrow_mut() = Some(Box::new(f));
    }

    /// Install a callback for Enter in the single-line editor, the action Android's
    /// IME sends a single-line `EditText`. The multi-line editor has none: GTK inserts
    /// the newline and it is reported as an edit.
    pub fn connect_editor_activate<F: Fn() + 'static>(&self, f: F) {
        *self.editor_activated.borrow_mut() = Some(Box::new(f));
    }

    /// devctl's `paste`: insert at the caret, replacing a selection as Ctrl+V does.
    /// The signals are synchronous, so the changed callback has run on return. There
    /// is no `editor_seeding` guard because this is input. Newlines become spaces,
    /// this being the single-line widget. The caller has checked a box has focus.
    pub fn editor_paste_at_caret(&self, text: &str) -> usize {
        let text = text.replace('\n', " ");
        self.editor.delete_selection();
        let mut pos = self.editor.position();
        self.editor.insert_text(&text, &mut pos);
        self.editor.set_position(pos);
        self.editor.text().chars().count()
    }

    /// devctl's `settext`: replace the whole contents and put the caret at the end.
    /// Not select-all and paste; see `clipboard::set_text`. Newlines become spaces.
    pub fn editor_set_text(&self, text: &str) -> usize {
        let text = text.replace('\n', " ");
        self.editor.set_text(&text);
        self.editor.set_position(text.chars().count() as i32);
        self.editor.text().chars().count()
    }

    /// The multi-line counterpart of [`Self::editor_paste_at_caret`]. Newlines are
    /// kept.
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

    /// Place or hide the editor over the canvas, the desktop's counterpart of
    /// Android's transparent `EditText`. Subsurface stacking is the caller's job.
    ///
    /// **The widget owns the text; this only seeds it**, writing when it differs: a
    /// blind `set_text` each tick resets the selection and comes back through
    /// [`Self::connect_editor_changed`] as typing.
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

        // CSS, not Pango attributes, because GTK paints the caret from
        // `caret-color` and ignores a foreground attribute, giving a white caret
        // on Roblox's light search field. Both editors share one sheet since only
        // one is visible.
        let rgb = format!(
            "#{:02x}{:02x}{:02x}",
            (overlay.text_color >> 16) & 0xff,
            (overlay.text_color >> 8) & 0xff,
            overlay.text_color & 0xff
        );
        self.editor_css.load_from_string(&editor_colour_sheet(&rgb));

        self.editor_active_multiline.set(overlay.multiline);
        // Each branch returns the rectangle it drew at, which the input-region
        // punch must match: a `Top` or `Bottom` editor is shorter than the box
        // (`the_editor_is_clickable_where_it_is_drawn`).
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

    /// The single-line branch of [`Self::set_text_overlay`].
    fn set_singleline_overlay(&self, overlay: &TextOverlay<'_>, x: i32, y: i32, w: i32, h: i32) -> Rect {
        // Absolute size: the engine's `fontSize` is in the same units as the
        // rectangle, so no DPI conversion. **Not a CSS `font-size`**, which the
        // desktop's text scaling multiplies.
        let attrs = gtk::pango::AttrList::new();
        attrs.insert(gtk::pango::AttrSize::new_size_absolute(
            (overlay.font_size.max(1.0) * gtk::pango::SCALE as f32).round() as i32,
        ));
        // The family matters as much as the size, or focusing redraws the string
        // in the desktop font. Weight and style apply only with a family, or they
        // would restyle that font.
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

        // Set on every call: one widget serves every box, so a `Right` box must
        // not leak into the next.
        self.editor.set_alignment(gtk_xalign(overlay.x_alignment));

        // GTK's own masking, not bullets, so the widget holds the real text and
        // caret, paste and selection mean what they say.
        self.editor.set_visibility(!overlay.password);

        // **Masking does not imply the purpose**: without it an IME may offer
        // candidates for, and learn, a password. Set both ways, since one widget
        // serves every box.
        self.editor.set_input_purpose(if overlay.password {
            gtk::InputPurpose::Password
        } else {
            gtk::InputPurpose::FreeForm
        });

        // No clipboard guard on purpose: GTK copies the invisible char, not the
        // password, so disabling `clipboard.copy` would protect nothing.

        if self.editor.text() != overlay.text {
            self.editor_seeding.set(true);
            self.editor.set_text(overlay.text);
            self.editor.set_position(overlay.caret_chars);
            self.editor_seeding.set(false);
        }

        // Measured after the attributes are set, since the natural height is the
        // drawn font's line height. `Center` leaves `y`/`h` unchanged.
        let (_, natural_h, _, _) = self.editor.measure(gtk::Orientation::Vertical, -1);
        let (y, h) = vertical_placement(overlay.y_alignment, y, h, natural_h);

        self.editor.set_size_request(w, h);
        self.text_layer.move_(&self.editor, x as f64, y as f64);

        // A synthesised placement floats over whatever is there, such as Roblox's
        // white search dropdown, where white text is invisible without a backing.
        if overlay.fallback {
            self.editor.add_css_class("cordial-text-fallback");
        } else {
            self.editor.remove_css_class("cordial-text-fallback");
        }

        self.editor.set_visible(true);
        if !self.editor.has_focus() {
            // **`grab_focus_without_selecting`**: a plain `grab_focus` selects
            // everything (`gtk-entry-select-on-focus`), and the next keystroke
            // replaces the box's contents.
            self.editor.grab_focus_without_selecting();
        }
        // **Do not touch the selection here.** This repaint follows every cursor
        // move, so collapsing it would destroy each selection the user makes.
        (x, y, w, h)
    }

    /// The multi-line branch of [`Self::set_text_overlay`]. Styled through
    /// [`Self::editor_multiline_tag`], never shrunk ([`multiline_placement`]), and not
    /// masked: no masked box has been seen with `multiline=1`, and drawing one
    /// unmasked beats drawing nothing.
    fn set_multiline_overlay(&self, overlay: &TextOverlay<'_>, x: i32, y: i32, w: i32, h: i32) -> Rect {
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
            // Reset to the default, so one box's weight does not carry to the next.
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
            // Inside the guard: a cursor move after `set_text` fires the cursor
            // signal, which would send the engine's own text back to it.
            let at = buffer.iter_at_offset(overlay.caret_chars.max(0));
            buffer.place_cursor(&at);
            self.editor_multiline_seeding.set(false);
        }
        // The `changed` handler covers typing; this covers the seed above and a
        // change of style alone, which fires no `changed`.
        let (start, end) = buffer.bounds();
        buffer.apply_tag(tag, &start, &end);
        // Only when the runtime's caret differs from the widget's, so a tick does
        // not fight the user's cursor. Guarded like the seed: the runtime already
        // has this caret, and reporting it back reads as the player's own move.
        let target = buffer.iter_at_offset(overlay.caret_chars.max(0));
        if buffer.iter_at_mark(&buffer.get_insert()).offset() != target.offset() {
            self.editor_multiline_seeding.set(true);
            buffer.place_cursor(&target);
            self.editor_multiline_seeding.set(false);
        }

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
            // `TextView` has no `gtk-entry-select-on-focus`, so a plain `grab_focus`
            // selects nothing. `UNVERIFIED` against a real multi-line box
            // (docs/analysis/log-text-entry.md).
            self.editor_multiline.grab_focus();
        }
        (x, y, w, h)
    }

    /// The `wl_display` GTK opened. Everything native (the engine's surface and
    /// subsurface, Mesa's WSI and EGL) must use this connection: object ids are scoped
    /// to it, so a second one makes buffers that cannot attach here.
    pub fn wl_display(&self) -> Option<*mut c_void> {
        let display = WidgetExt::display(&self.window).downcast::<gdk4_wayland::WaylandDisplay>().ok()?;
        display.wl_display_raw().map(std::ptr::NonNull::as_ptr)
    }

    /// GDK's own `wl_pointer` for the default seat, borrowed; GDK keeps ownership.
    /// Constraints on a second `wl_pointer` can report `locked` without holding GDK's
    /// cursor, letting the host pointer leave the window.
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

    /// A web-view dialog is up, so the input region must stop punching out the
    /// canvas; see [`input_region`].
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

    /// Make the window see-through so a lowered engine subsurface is visible, or
    /// opaque again when it is raised back.
    ///
    /// Paired with `set_engine_stacking`: GTK paints the window background across
    /// the canvas area, so declaring the region non-opaque is not enough.
    ///
    /// Deliberately not the default state (a transparent toplevel is invisible once
    /// the engine stops painting).
    pub fn set_canvas_see_through(&self, on: bool) {
        if on {
            // **Every layer, not just the window.** `AdwToolbarView` paints its own
            // `@window_bg_color` over the canvas, so with only the toplevel
            // transparent a lowered engine stays hidden.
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
    /// **The only place it is written**: a second writer for the editor's hole was
    /// overwritten every pump tick. No hole under the editor swallows its clicks, and
    /// a hole with no editor drops the game's. The opaque region differs, since the
    /// editor is drawn transparent over the canvas.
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

    /// Record where the engine's canvas is and rewrite both regions. It is cut from
    /// the opaque region so a lowered engine shows, and from the input region so it
    /// can be clicked there. Call on every allocation change, because GTK recomputes
    /// its own regions on resize.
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
        // Refreshed even on a cached key: GTK replaces the input region whenever
        // it lays the window out, at an unchanged size too. GDK drops an
        // identical one.
        self.refresh_input_region();
    }

    /// Tell the compositor which part of the parent surface it may skip.
    ///
    /// **Call on stacking changes as well as geometry**: lowering the canvas moves
    /// nothing, so a stale, fully opaque region hides the engine (ADR-029).
    fn refresh_opaque_region(&self) {
        let Some(surface) = self.window.surface() else { return };
        Self::write_opaque_region(&surface, self.compute_opaque_region());
    }

    fn write_opaque_region(surface: &gtk::gdk::Surface, region: Option<Option<gtk::cairo::Region>>) {
        match region {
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
                // Deprecated since GDK 4.16, whose own computed region is the
                // whole surface: it cannot see through to a subsurface.
                #[allow(deprecated)]
                surface.set_opaque_region(Some(&region));
            }
        }
    }

    /// The opaque region, computed but not sent, so [`Self::opaque_region_rects`] can
    /// hand the same shape to `set_engine_stacking` for the commit that lowers the
    /// canvas. `None`: leave the region alone. `Some(None)`: nothing is opaque.
    /// Otherwise the window, corner-safe, minus the canvas.
    fn compute_opaque_region(&self) -> Option<Option<gtk::cairo::Region>> {
        Self::opaque_region(&self.window, &self.toolbar, self.canvas_rect.get(), &self.opaque_unsized)
    }

    /// [`Self::compute_opaque_region`] without a `self`, for the surface's layout
    /// signal.
    fn opaque_region(
        window: &gtk::Window,
        toolbar: &adw::ToolbarView,
        canvas_rect: Option<Rect>,
        opaque_unsized: &std::cell::Cell<bool>,
    ) -> Option<Option<gtk::cairo::Region>> {
        let surface = window.surface()?;
        let (sw, sh) = (surface.width(), surface.height());
        if sw <= 0 || sh <= 0 {
            return None;
        }

        // Subtract only the canvas rectangle, lowered or not. Dropping the whole
        // surface from the region turns the title bar translucent when a text box
        // takes focus.
        let (x, y, w, h) = canvas_rect?;

        // The window, not the surface, which carries the translucent decoration
        // shadow: claimed opaque, it drags a stale halo around.
        let (dx, dy) = window.surface_transform();
        let (ww, wh) = (window.width(), window.height());
        let Some((ox, oy, ow, oh)) = opaque_bounds(ww, wh, sw, sh, dx, dy) else {
            // **No usable size means claim nothing, not the whole surface**, which
            // includes the shadow. `width` reads zero while unmapped, so a
            // minimise gets here.
            if !opaque_unsized.replace(true) {
                tracing::debug!(
                    target: "window",
                    "no window size to build an opaque region from (window {ww}x{wh}, surface {sw}x{sh}); claiming nothing until it has one"
                );
            }
            return Some(None);
        };
        if opaque_unsized.replace(false) {
            tracing::debug!(target: "window", "window size is back ({ww}x{wh}); opaque region rebuilt");
        }

        // Never claim more than the toolbar view painted: the window's size can
        // run ahead while shrinking, showing transparent black beside the corner.
        let (ox, oy, ow, oh) = match toolbar.compute_bounds(window) {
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

    /// [`Self::compute_opaque_region`] as surface-coordinate rectangles, for
    /// `set_engine_stacking`, which must send something in this commit, so "leave it
    /// alone" and "nothing" are both empty.
    pub fn opaque_region_rects(&self) -> Vec<Rect> {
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

    /// Whether the compositor still considers this window visible. `None` means there
    /// is no toplevel yet: the caller throttles on this and must not throttle during
    /// bring-up. `MINIMIZED` counts beside xdg-shell 6's `SUSPENDED` because a
    /// compositor may report only that. What a *covered* window reports is not
    /// established.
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

    /// Minimise or restore from code, for testing, like [`Self::set_fullscreen`].
    pub fn set_minimised(&self, on: bool) {
        if on {
            self.window.minimize();
        } else {
            self.window.present();
        }
    }

    /// The physical size in millimetres of the monitor this window is on, which the
    /// engine uses to judge how large its interface looks. `None` without a surface
    /// or a reported size, as on virtual outputs.
    pub fn monitor_physical_mm(&self) -> Option<(i32, i32)> {
        let surface = self.window.surface()?;
        let display = WidgetExt::display(&self.window);
        let monitor = display.monitor_at_surface(&surface)?;
        let (w, h) = (monitor.width_mm(), monitor.height_mm());
        (w > 0 && h > 0).then_some((w, h))
    }

    /// Where the content slot sits inside the toplevel's surface, as `(x, y, w, h)`
    /// in surface coordinates. libadwaita draws the shadow inside its `wl_surface`,
    /// so without `surface_transform` the engine lands under the shadow.
    pub fn content_rect(&self) -> Option<Rect> {
        let bounds = self.content.compute_bounds(&self.window)?;
        let (dx, dy) = self.window.surface_transform();
        let w = bounds.width().round() as i32;
        let h = bounds.height().round() as i32;
        if w <= 0 || h <= 0 {
            return None;
        }
        Some(((bounds.x() as f64 + dx).round() as i32, (bounds.y() as f64 + dy).round() as i32, w, h))
    }

    /// Rows at the foot of the content area the engine's surface must leave
    /// uncovered now, so that GTK gets frames (ADR-056). `lowering`: something wants
    /// the engine's surface under the window.
    pub fn uncovered_rows(&self, lowering: bool) -> i32 {
        // Neither holds only under KWin's own bar, and KWin sends frames to a covered
        // window. A revealed bar counts because it is asked for before GTK has laid
        // it out, and until then the engine still covers everything.
        let starved_if_covered = self.anchor.is_visible() || self.toolbar.reveals_top_bars();
        let covered = starved_if_covered
            && self
                .content
                .compute_bounds(&self.window)
                .is_some_and(|b| b.height().round() as i32 >= self.window.height());
        rows_to_uncover(self.row_on_demand, covered, lowering, self.painting.get().busy())
    }

    /// Run whatever GTK has queued, without blocking. Bounded, because an animation
    /// can keep the context ready for ever and the engine's message pump calls this.
    pub fn pump(&self) {
        let ctx = glib::MainContext::default();
        for _ in 0..32 {
            if !ctx.iteration(false) {
                break;
            }
        }
        self.refresh_regions_on_resize();
    }

    /// Rewrite both regions when the window or surface changed size. GDK resends the
    /// last opaque region on every configure, so a shrink would leave a stale one that
    /// paints the header's corner black.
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

    /// Iterate until the window is realised and laid out, or give up. A subsurface
    /// needs both: `wl_surface` is null before realise, and the content size is zero
    /// before the first layout.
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

    /// Repaint the toplevel now. **Only for `CORDIAL_STACKING_GATE=off`** (ADR-047),
    /// the control; the normal restack waits for a committed frame through
    /// [`Self::arm_present_probe`].
    ///
    /// Lowering the engine's surface and the transparent background must reach the
    /// compositor together, or a frame shows the engine hidden behind an opaque
    /// parent. Best effort: nothing can force a frame the compositor has not asked
    /// for.
    pub fn repaint_now(&self) {
        self.window.queue_draw();

        // **Wait for the paint.** `pump`'s 32 iterations can all go on backlogged
        // events, and the canvas would be lowered under a still opaque parent.
        // 40 ms is a couple of ticks at 60 Hz, paid only on a stacking change.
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

    /// Prepare the window for the canvas to be lowered beneath it (transparent
    /// background, both regions, a redraw, the frame clock kept ticking) and start
    /// waiting for proof the compositor has it (ADR-047). The canvas stays on top:
    /// the caller polls [`Self::present_probe_committed`] and restacks only then, or
    /// calls [`Self::disarm_present_probe`].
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

    /// Whether GTK has committed a frame, laid out after [`Self::arm_present_probe`],
    /// that the compositor has presented.
    ///
    /// **`after-paint` is not that**: it fires even when the render was skipped and no
    /// `attach` follows. A frame gets a presentation time only after
    /// `wp_presentation_feedback.presented`, which needs a commit, and the caller
    /// sends none of its own meanwhile. `after-paint` is used only without
    /// `wp_presentation`.
    ///
    /// INFERRED: a presented frame necessarily attached a buffer.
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

    /// Ask GTK to repaint and so commit the toplevel. `wl_subsurface.set_position` is
    /// double-buffered on the parent, and GTK commits only when it has drawn.
    pub fn queue_commit(&self) {
        self.window.queue_draw();
    }

    /// Fullscreen from code: a test cannot press the button without injecting input
    /// at the compositor (ADR-011). Reached through
    /// `android::wayland::instr_set_fullscreen`.
    pub fn set_fullscreen(&self, on: bool) {
        if on {
            self.window.fullscreen();
        } else {
            self.window.unfullscreen();
        }
    }

    /// Change the title-bar preference while the window is up (ADR-044). The window
    /// keeps its size, so the bar's height comes out of the canvas. A bar the user
    /// asked to see is not revealed under a fullscreen game.
    pub fn set_title_bar(&self, choice: crate::title_bar::TitleBar) {
        self.title_bar.set(choice);
        reveal_at_once(&self.toolbar, reveals_own_bar(self.server_side, choice, self.window.is_fullscreen()));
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

    /// Say `text` in a bar under the game until it is dismissed, replaced or
    /// [`NOTICE_TIME`] old; `None` takes it down.
    ///
    /// Beside the game and not over it: the canvas is a surface on top of GTK's, so
    /// a toast would need it lowered and would cover the page's own buttons. At the
    /// foot, because KWin's title bar and fullscreen both hide the top bars.
    pub fn set_notice(&self, text: Option<&str>) {
        if let Some(old) = self.notice.take() {
            self.toolbar.remove(&old);
        }
        let Some(text) = text else { return };
        let banner = adw::Banner::new(text);
        banner.set_use_markup(false);
        banner.set_button_label(Some("Dismiss"));
        banner.connect_button_clicked(|b| b.set_revealed(false));
        self.toolbar.add_bottom_bar(&banner);
        banner.set_revealed(true);
        let weak = banner.downgrade();
        glib::timeout_add_local_once(NOTICE_TIME, move || {
            if let Some(banner) = weak.upgrade() {
                banner.set_revealed(false);
            }
        });
        self.notice.replace(Some(banner));
    }

    /// The preference in force.
    pub fn title_bar(&self) -> crate::title_bar::TitleBar {
        self.title_bar.get()
    }
}

/// Whether the toplevel's input region should cover the canvas too (`modal` to
/// [`input_region`]). A web-view dialog is modal. KWin activates the pointer lock
/// only inside the toplevel's input region, so while the canvas is on top and the
/// lock path wants it the cut-out must go; the subsurface's own region still takes
/// the clicks. Not while see-through, when the editor needs the usual cut-out.
fn claims_whole_window(dialog_up: bool, canvas_in_input_region: bool, see_through: bool) -> bool {
    cordial_window_policy::claims_whole_window(dialog_up, canvas_in_input_region, see_through)
}

/// The parent surface's input region: everything but the canvas, plus the
/// editor's rectangle.
///
/// **Two coordinate spaces**: `content` is in surface coordinates, `editor` in the
/// content area's (as `gtk::Fixed::move_` uses). Without the offset the hole lands
/// a header bar too high: visible text, unclickable. `surface` includes any CSD
/// shadow and is widened to cover the content if briefly smaller.
fn input_region(surface: (i32, i32), content: Rect, editor: Option<Rect>, modal: bool) -> gtk::cairo::Region {
    let (cx, cy, cw, ch) = content;
    let w = surface.0.max(cx + cw);
    let h = surface.1.max(cy + ch);
    let region = gtk::cairo::Region::create_rectangle(&gtk::cairo::RectangleInt::new(0, 0, w, h));
    // **A web-view dialog wants the whole window**: it draws over the canvas,
    // and the hole would send its clicks to the engine.
    //
    // **Do not give the canvas an empty input region instead**: with this hole
    // in the parent, clicks then fall through to whatever is behind.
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

/// Height of the strip that keeps the host surface visible: one pixel when there
/// is no header bar, else zero. Whether the engine leaves it uncovered all the time
/// or only on demand is [`row_on_demand`]. With the engine covering the whole GTK surface the
/// compositor sends it no frame callbacks or presentation feedback, and
/// [`cordial_host_core::stacking_gate`] waits for ever (ADR-056).
pub const fn visibility_anchor_height(top_bars_revealed: bool) -> i32 {
    if top_bars_revealed {
        0
    } else {
        1
    }
}

/// [`visibility_anchor_height`], unless `CORDIAL_VISIBILITY_ANCHOR=off`, the
/// control for measurements. Read each time so a test can flip it.
fn anchor_height(top_bars_revealed: bool) -> i32 {
    match std::env::var("CORDIAL_VISIBILITY_ANCHOR").as_deref() {
        Ok("off") | Ok("0") => 0,
        _ => visibility_anchor_height(top_bars_revealed),
    }
}

/// Whether GTK is waiting for the compositor to answer a frame, and since when it
/// is or is not.
#[derive(Clone, Copy)]
struct Painting {
    waiting: bool,
    since: Instant,
}

impl Painting {
    fn busy(self) -> bool {
        self.waiting || self.since.elapsed() < GTK_QUIET
    }
}

/// Follow whether `window` has a frame in hand.
///
/// **This is what covers everything that is not a text box**: leaving fullscreen, a
/// notice, a new scale. A quiet GTK can paint one frame, covered or not, and has to
/// be answered before the next. So any change paints once, that uncovers the row,
/// and it stays uncovered until GTK is done; no list of what may paint is kept.
///
/// A frozen frame clock delivers no phase at all, so one asked for after each paint
/// comes when the compositor has answered. `GdkFrameTimings` cannot say it: a tick
/// that paints nothing also counts as a frame, and need not ever be complete.
///
/// **Never asked for from inside the paint.** GTK 4.14, which the AppImage carries,
/// then starts the next cycle at once, and a clock something keeps ticking runs
/// thousands of empty frames a second: [`HostWindow::pump`] spent its whole budget on
/// them and web pages stood still.
fn watch_painting(window: &gtk::Window) -> std::rc::Rc<std::cell::Cell<Painting>> {
    let painting = std::rc::Rc::new(std::cell::Cell::new(Painting { waiting: true, since: Instant::now() }));
    let state = painting.clone();
    window.connect_realize(move |w| {
        let Some(clock) = w.frame_clock() else { return };
        let (asked, answered) = (state.clone(), state.clone());
        let ask_pending = std::rc::Rc::new(std::cell::Cell::new(false));
        clock.connect_after_paint(move |clock| {
            asked.set(Painting { waiting: true, since: Instant::now() });
            if ask_pending.replace(true) {
                return;
            }
            let (clock, ask_pending) = (clock.downgrade(), ask_pending.clone());
            glib::timeout_add_local_once(ASK_AFTER_PAINT, move || {
                ask_pending.set(false);
                // By itself this phase runs no paint, so it does not keep the clock going.
                if let Some(clock) = clock.upgrade() {
                    clock.request_phase(gtk::gdk::FrameClockPhase::FLUSH_EVENTS);
                }
            });
        });
        clock.connect_flush_events(move |_| {
            if answered.get().waiting {
                answered.set(Painting { waiting: false, since: Instant::now() });
            }
        });
    });
    painting
}

/// How long after a paint to ask the clock whether it was answered. About a frame,
/// and well under [`GTK_QUIET`], which it adds to.
const ASK_AFTER_PAINT: Duration = Duration::from_millis(16);

/// How long GTK must have been idle before the engine's surface covers the row
/// again. Longer than a frame, so an animation does not make the row blink.
const GTK_QUIET: Duration = Duration::from_millis(250);

/// How much shorter than the content area the engine's surface is shown. A window
/// that is never wholly covered gets no direct scanout and, on GNOME, no variable
/// refresh rate, so the row is uncovered only while GTK has something to paint.
const fn rows_to_uncover(on_demand: bool, covered: bool, lowering: bool, gtk_painting: bool) -> i32 {
    (on_demand && covered && (lowering || gtk_painting)) as i32
}

/// Whether the row can be uncovered by shortening the engine's surface, which
/// takes `wp_viewporter`. `CORDIAL_VISIBILITY_ANCHOR=always` keeps the permanent
/// row, to compare the two on one binary.
fn row_on_demand(setting: Option<&str>, can_shorten: bool) -> bool {
    can_shorten && !matches!(setting, Some("off" | "0" | "always"))
}

fn can_uncover_the_row() -> bool {
    row_on_demand(
        std::env::var("CORDIAL_VISIBILITY_ANCHOR").ok().as_deref(),
        // The runtime makes no viewport with this set (`no_canvas_clamp`).
        std::env::var_os("CORDIAL_NO_CANVAS_CLAMP").is_none() && compositor_offers("wp_viewporter"),
    )
}

/// The one-pixel strip at the foot of the window (see
/// [`visibility_anchor_height`]). With `under`, it lies on that overlay beneath the
/// engine's surface and takes no room; [`HostWindow::uncovered_rows`] says when to
/// uncover it. Otherwise it is a bottom bar rather than a canvas margin, so the
/// toolbar view stays the only source of `content_rect`. Black, because a white
/// line under a game reads as a defect.
fn install_visibility_anchor(toolbar: &adw::ToolbarView, under: Option<&gtk::Overlay>) -> gtk::Box {
    let anchor = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    anchor.add_css_class("cordial-visibility-anchor");
    anchor.set_height_request(visibility_anchor_height(false));
    anchor.set_can_target(false);
    anchor.set_visible(anchor_height(toolbar.reveals_top_bars()) > 0);
    match under {
        Some(overlay) => {
            anchor.set_valign(gtk::Align::End);
            overlay.add_overlay(&anchor);
        }
        None => toolbar.add_bottom_bar(&anchor),
    }
    // Every writer of the reveal -- the fullscreen handler, the live
    // title-bar setting, `with_canvas` -- goes through the property, so one
    // notify keeps the strip right for all of them.
    let strip = anchor.clone();
    toolbar.connect_reveal_top_bars_notify(move |t| {
        strip.set_visible(anchor_height(t.reveals_top_bars()) > 0);
    });
    anchor
}

/// Whether KWin is drawing a bar over the game window, when the strip is not
/// needed: KWin still sends frames to a covered surface, sway does not. Asked by a
/// protocol only KWin has. Not in fullscreen or with the bar hidden: what KWin sends
/// during real direct scan-out is unmeasured (ADR-056, ADR-074).
fn kwin_shows_its_bar(server_side: bool, decorated: bool, fullscreen: bool) -> bool {
    server_side && decorated && !fullscreen && compositor_offers("org_kde_kwin_server_decoration_palette_manager")
}

/// Whether the compositor will draw the game window's title bar (ADR-074).
///
/// Asks for KDE's protocol, the one GTK 4 speaks: with only
/// `zxdg_decoration_manager_v1` GTK would draw a bar the setting cannot restyle.
/// Offering is not preferring, so this asks what GTK does (a realised window's
/// `csd` class). Hyprland offers, prefers and then draws nothing, leaving no close
/// button, so it gets Cordial's bar. `CORDIAL_SERVER_DECORATIONS=off` is the way
/// back.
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

/// Show or hide the header bar without sliding it. The canvas gets the bar's room,
/// so every step of a slide is a resize the engine rebuilds its frame buffers for:
/// about 26 of them for each change at 180 Hz.
fn reveal_at_once(toolbar: &adw::ToolbarView, reveal: bool) {
    let settings = toolbar.settings();
    settings.set_gtk_enable_animations(false);
    toolbar.set_reveal_top_bars(reveal);
    // Back to the desktop's own choice.
    settings.reset_property("gtk-enable-animations");
}

/// Whether Cordial's own header bar shows. Never when the compositor draws one.
const fn reveals_own_bar(server_side: bool, choice: crate::title_bar::TitleBar, fullscreen: bool) -> bool {
    !server_side && choice.revealed(fullscreen)
}

/// A first guess at the header bar's height, for the initial window size only;
/// [`HostWindow::content_rect`] reads the real one.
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
    fn layout() -> ((i32, i32), Rect, Rect) {
        ((1280, 720), (0, 47, 1280, 673), (332, 10, 592, 36))
    }

    /// fontconfig's weight scale is not Pango's (Regular is 80 against 400). The
    /// numbers are what fontconfig reports for fonts Roblox ships.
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

    /// [`gtk_justification`] must agree with [`gtk_xalign`] for every ordinal.
    #[test]
    fn justification_maps_every_ordinal_and_defaults_left() {
        assert_eq!(gtk_justification(0), gtk::Justification::Left);
        assert_eq!(gtk_justification(1), gtk::Justification::Right);
        assert_eq!(gtk_justification(2), gtk::Justification::Center);
        assert_eq!(gtk_justification(99), gtk::Justification::Left);
    }

    /// **A window with no size must claim nothing opaque, not everything**: the
    /// surface carries the shadow. `GtkWindow::width` reads zero while unmapped, as
    /// when minimised.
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

    /// `Center` is the only alignment measured, so it must pass `y`/`h` through
    /// untouched; `Top` and `Bottom` are checked against the arithmetic only and
    /// are UNVERIFIED on a real box.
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

    /// A multi-line box gets the whole rectangle, whatever it aligns to.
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

    /// A line taller than its box must clamp, not draw outside it or give `Bottom` a
    /// negative offset.
    #[test]
    fn vertical_placement_clamps_a_natural_height_taller_than_the_box() {
        assert_eq!(vertical_placement(0, 10, 22, 40), (10, 22));
        assert_eq!(vertical_placement(2, 10, 22, 40), (10, 22));
    }

    /// While a dialog is up the whole window takes clicks: an `AdwDialog` is drawn
    /// over the canvas.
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

    /// A closed dialog must give the canvas back, or GTK swallows every click and the
    /// game stops responding to the mouse.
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
        // The editor draws at content-relative (332, 10), on screen (332, 57).
        // A hole at (332, 10) is in the header bar and misses the field.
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
        // The unoffset position is header bar, which already takes input, so
        // adding the editor there changes nothing while the field stays
        // subtracted.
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
        // GTK owns the toplevel, so this constant is what reaches the wire;
        // ADR-009 is why the two must agree.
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
        // A title naming the wrong backend is worse than none, so any suffix
        // has to be justified.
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
        // A window must fit the monitor it lands on, not the union of them
        // (here 3440x1440 beside 1920x1200).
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

    /// One pixel stays uncovered exactly when there is no header bar.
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
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::set_var("CORDIAL_VISIBILITY_ANCHOR", "off") };
        let off = (anchor_height(true), anchor_height(false));
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::remove_var("CORDIAL_VISIBILITY_ANCHOR") };
        let on = (anchor_height(true), anchor_height(false));
        assert_eq!(off, (0, 0));
        assert_eq!(on, (0, 1));
    }

    #[test]
    fn the_row_is_uncovered_only_while_gtk_needs_a_frame() {
        assert_eq!(rows_to_uncover(true, true, false, false), 0, "a quiet game covers the window");
        assert_eq!(rows_to_uncover(true, true, true, false), 1, "a text box or dialog");
        assert_eq!(rows_to_uncover(true, true, false, true), 1, "leaving fullscreen, a notice");
        assert_eq!(rows_to_uncover(true, false, true, true), 0, "a bar or notice is uncovered already");
        assert_eq!(rows_to_uncover(false, true, true, true), 0, "off, or the permanent row");
    }

    #[test]
    fn the_permanent_row_stays_where_the_engine_cannot_be_shortened() {
        assert!(row_on_demand(None, true));
        assert!(!row_on_demand(None, false));
        assert!(!row_on_demand(Some("always"), true));
        assert!(!row_on_demand(Some("off"), true));
    }

    #[test]
    fn gtk_inspector_is_disabled_unless_explicitly_requested() {
        assert!(should_disable_gtk_inspector(None));
        assert!(should_disable_gtk_inspector(Some("")));
        assert!(should_disable_gtk_inspector(Some("0")));
        assert!(should_disable_gtk_inspector(Some("false")));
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
