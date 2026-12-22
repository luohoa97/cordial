//! The one window Cordial has: an `AdwWindow` carrying an `AdwToolbarView`,
//! a header bar, and a content slot.
//!
//! [ADR-002](../../../docs/adr/ADR-002-core-shell-and-ui-handoff.md) gives core
//! a shell — window, chooser, an escape hatch — and
//! [ADR-011](../../../docs/adr/ADR-011-wayland-and-libadwaita.md) says of that
//! shell and the engine's host window that they "are the same window", because
//! "building the engine's host window as a bare Wayland surface would mean
//! building the shell twice, and the second one would have to inherit the theme
//! anyway". This module is where that sentence stops being an intention: the
//! shell binary fills the content slot with the chooser, and `cordial-runtime`
//! fills it with the engine's Wayland subsurface. One window definition, two
//! callers.
//!
//! It stays deliberately thin. Anything that grows — settings, themes,
//! plugin-contributed views — belongs to the UI plugin, not here.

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
/// `WTF::applicationID()` takes `g_application_get_default()`'s id, else
/// `g_get_prgname()` *if* that is a valid application id, else
/// `org.webkit.app-<sha256 of the executable path>`. `Cordial` has no dot, so
/// `cordial-run` -- which has no `GApplication` -- got the hashed name. Inside
/// the Flatpak, WebKit spawns the web process through the portal's
/// sub-sandbox and names an AT-SPI bus name after that id; the portal insists
/// the name be prefixed by the real app id and refuses, and WebKit turns the
/// refusal into a `g_error`. Measured on 0.24.1: opening any in-app web window
/// ended the whole client with `Invalid sandbox a11y own name ... doesn't
/// match app id`.
///
/// A bare default `GApplication` supplies the right answer without touching
/// the window. GTK4's Wayland backend reads the `xdg_toplevel` app_id from the
/// toplevel's own D-Bus properties, which only a `GtkApplication` association
/// sets, and otherwise from the program name -- so `Cordial` stays what the
/// compositor sees and ADR-009 is undisturbed. It is never registered, because
/// the shell already owns this bus name and only the id is wanted.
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

/// What the header bar says.
///
/// It used to name the graphics backend and the name it gave was "OpenGL ES",
/// which is false: the engine reaches its landing page through Vulkan on both
/// backends — 547, 548 and 550 `vkQueuePresentKHR` calls over three
/// consecutive 25-second runs, with every GLES counter at zero in the same
/// runs. A title bar is a poor place to report something that can change at
/// run time and an even poorer place to report it wrongly, so it now reports
/// nothing about graphics at all; `CORDIAL_COUNT_GL=1` answers the question
/// the backend suffix was trying to answer, and answers it with counts.
/// The version is what `git describe` says, not what `Cargo.toml` says — see
/// `build.rs`. On a tag that is the tag alone; off one it carries the distance
/// and the hash so a bug report identifies a commit rather than a range of
/// dozens; and with uncommitted changes it ends in `-dirty`, which is the case
/// that matters most here. A binary built from a working tree several agents
/// were editing looked exactly like a committed one, and an afternoon went into
/// a regression nobody could attribute to a tree.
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
/// window exists.
///
/// Wayland does not let a client choose, or even learn in advance, which
/// output its toplevel will be mapped on — that is the compositor's decision
/// and it is communicated after the fact, through `wl_surface.enter`. So the
/// size passed to `gtk_window_set_default_size` has to fit *whichever* monitor
/// the window lands on, and the smallest one is the only bound that does.
///
/// A second pass was tried and dropped: once the window is mapped,
/// `gdk_display_get_monitor_at_surface` says which output it really landed on,
/// which would allow a tighter clamp. It buys nothing — the build-time bound
/// already fits every monitor — and it costs a second `set_default_size` on a
/// window the engine is about to take its geometry from. `content_rect` is
/// where the subsurface's position, every pointer coordinate and the IME's
/// cursor rectangle come from, so it is not somewhere to perturb for a bound
/// that is already sufficient.
///
/// **Measured, on a 3440x1440 monitor beside a 1920x1200 one.** Asking for
/// 5000x1300: without this clamp the same tree yields a 3440x1301 window —
/// the whole width of the first screen — and the binary built from the
/// commit before it yields 5000x1300, which is the reported bleed. With it,
/// 1824x1058, twice each. The default 1280x720 is unaffected either way.
fn smallest_monitor() -> Option<(i32, i32)> {
    monitor_geometries().into_iter().min_by_key(|(w, h)| (*w as i64) * (*h as i64))
}

/// Bring GTK up for a process that is hosting the engine's Wayland surface.
///
/// Two things here are not the defaults and both were paid for.
///
/// The backend is forced to Wayland because the engine's surface has to be a
/// subsurface of a *Wayland* surface or it cannot be a subsurface at all. That
/// is a requirement of the caller, not a preference.
///
/// It takes both a call and an environment variable, which is worth spelling
/// out because the obvious half does not work. This developer's session — an
/// ordinary GNOME Wayland one — exports `GDK_BACKEND=x11`. With
/// `gdk_set_allowed_backends("wayland")` alone and that variable set, GTK 4.22
/// opens *no display at all* and `gtk_init_check` returns false with nothing
/// printed: under `GDK_DEBUG=misc` the trace reads `Skipping x11 backend` — so
/// the allowed-backends call was honoured — and then never says a word about
/// wayland, which the environment variable had already excluded. Two filters,
/// and their intersection was empty. The symptom is `Failed to initialize GTK`
/// and no window, so anyone who hits it will not guess.
///
/// The variable is only overwritten when it is set to something else, so on a
/// session that does not export it nothing here touches the environment. It is
/// still a process-global write with the engine's threads already running,
/// which is why it is conditional rather than unconditional.
///
/// `glib::set_prgname` because a window with no `GApplication` takes its
/// `xdg_toplevel.app_id` from the program name, which would otherwise be
/// `cordial-run`. See [`APP_ID`]. `claim_webkit_application_id` is the other
/// half of that, for WebKit rather than for the compositor.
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
/// `libroblox.so` is built for bionic, whose locale is always C, and under
/// `--host-libc` its number parsing and formatting resolve to glibc, which
/// honours the process locale. `gtk_init` calls `setlocale(LC_ALL, "")`, so on
/// a session with a decimal comma such as `es_ES` the engine's Home page laid
/// its rows out too short and the game tiles overlapped (#122). Starting the
/// same binary with `LC_NUMERIC=C` drew it correctly. Which of those calls the
/// layout goes through is `INFERRED`; nothing here looked inside the engine.
///
/// Called once from `cordial-run`'s `main`, before the engine has a thread,
/// because `setlocale` is not safe against one reading the locale. The GTK
/// entry points disable their own `setlocale` for the same reason: they run
/// when the window opens, and an `LC_NUMERIC=C` in the environment would not
/// survive an `LC_ALL` there.
///
/// Two categories by name, rather than `LC_ALL` with the numbers put back: the
/// engine imports `strftime` too, and `LC_TIME` from an `es_ES` session has it
/// write `sáb, 06 dic 2025`. `LC_CTYPE` and `LC_MESSAGES` are what GTK's input
/// methods and translations read.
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
/// A session was lost with this as its entire epitaph:
///
/// ```text
/// Gdk-Message: 14:10:43.968: Error 71 (Protocol error) dispatching to Wayland display.
/// ```
///
/// GDK prints that and calls `_exit(1)`. It names an errno and nothing else,
/// and 71 is `EPROTO` — the compositor rejected something the client sent.
/// libwayland *does* say which object and why, but GTK4 calls
/// `wl_log_set_handler_client` with a handler that logs at
/// `G_LOG_LEVEL_DEBUG`, and debug is dropped unless `G_MESSAGES_DEBUG` names
/// the domain. So the one line that answers the question is discarded by
/// default, roughly 50ms before the process dies.
///
/// Measured, by binding a global name mutter never advertised. Without this,
/// the whole of the output is the `Gdk-Message` above. With
/// `G_MESSAGES_DEBUG=all`, and now with this:
///
/// ```text
/// wl_registry#107: error 0: global wl_compositor (999999) is unavailable
/// ```
///
/// Installing a `Gdk`-domain handler rather than setting `G_MESSAGES_DEBUG`
/// keeps the other ~122 debug lines GDK emits per launch (portal settings,
/// mostly) out of the way; a handler registered here is called whatever
/// `G_MESSAGES_DEBUG` says, because that filter lives in GLib's *default*
/// handler and this replaces it for one domain.
///
/// The substring test is the weak part and is deliberately small. These are
/// the shapes libwayland uses when a connection is finished: `<interface>#<id>:
/// error <code>: <reason>` for a compositor-sent `wl_display.error`, and
/// `interface '<name>' has no event <n>` for an opcode past the end of one of
/// the hand-written tables in `cordial_runtime::android::wayland`. Missing a
/// third shape costs a diagnostic, not correctness — everything still goes to
/// GDK's own handler as well.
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
    /// shrinking it to one line -- see that function's history for why the
    /// shrink was the wrong failure mode for a box nothing could yet fill
    /// properly. `vertical_placement` no longer takes this at all, because a
    /// box this is true for never reaches it any more.
    pub multiline: bool,
    /// Roblox's `TextBox.TextWrapped`, constructor slot 13.
    ///
    /// Only consulted by the multi-line editor -- `gtk::Text` never wraps,
    /// being one line by definition, so a single-line box's own wrapping
    /// preference has nothing to apply to here.
    pub text_wrapped: bool,
}

/// GTK's `Editable::set_alignment` fraction for Roblox's `xAlignment`: `0.0`
/// is flush left, `1.0` flush right, `0.5` centred -- the same three points a
/// `TextXAlignment` names, just spelled as a fraction instead of an enum.
///
/// **The ordinal order was wrong here until 2026-09-26, and this is the
/// function it actually reached a pixel through.** Which slot carries the
/// value, and that it is `xAlignment` and not `font` (the two were genuinely
/// ambiguous from Cordial's own two-box capture -- both read `0` on both
/// boxes), is settled by mocktail's `NativeTextBoxInfo` constructor,
/// `src/jnivm/jnivm.cc:4016-4024` (Apache-2.0): its varargs reader lists the
/// six int arguments in declared order as `xAlignment, yAlignment, textColor,
/// font, textInputType, returnKeyType`, which is a fact about Roblox's
/// platform API rather than about mocktail's own implementation. But *which
/// ordinal means which alignment* is a different question mocktail's field
/// order says nothing about, and this file answered it by assuming
/// alphabetical order -- `Left, Center, Right` -- rather than checking.
/// Roblox's own published enum reference
/// (`create.roblox.com/docs/reference/engine/enums/TextXAlignment` and
/// `robloxapi.github.io/ref/enum/TextXAlignment.html`, cross-checked against
/// each other) gives `Left=0, Right=1, Center=2`: the enum was reindexed at
/// some point in Roblox's history, swapping `Right` and `Center`, and the
/// alphabetical guess landed on the pre-reindex order. Every box this project
/// has ever focused reads `xAlignment=Left` (`0`), which is unaffected by the
/// swap either way -- so nothing here had ever drawn a `Right` or `Center`
/// box to notice, and the maintainer's report of a game-defined box aligned
/// "from the right when it's supposed to be from the left" is consistent with
/// this: a `Right`-styled box (`1`) drew centred under the old mapping, and
/// (on a narrower box, or read at a glance) a wrongly-centred short line can
/// read as sitting off to the right of where a left-aligned line would start.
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

/// Where to draw a box's one line of text vertically, given Roblox's
/// `yAlignment`, as `(y, height)` to hand `gtk::Fixed::move_` and
/// `set_size_request` in place of the box's own `y`/`height`.
///
/// **`gtk::Text` has no vertical-alignment property**, because it is a
/// single-line widget and Pango simply centres whatever it is given within
/// the height it is allocated -- which is exactly why `Center` needed no code
/// at all: every box `cordial_textbox` has ever reported reads `yAlignment=1`
/// (Centre), and the measured caret centre already lands within 0.5px of the
/// box's own centre (`docs/analysis/log-text-entry.md`, 2026-08-30) by doing nothing. `Top` and
/// `Bottom` are approximated by shrinking the widget to its own natural line
/// height and anchoring that at the box's edge instead of letting it fill the
/// box and centre itself.
///
/// `natural_h` comes from `gtk::Widget::measure`, taken after the font
/// attributes are set, rather than from a guessed line-height multiple of the
/// font size -- there was nothing to measure a fudge factor against, since no
/// box this project has focused has ever used anything but `Center`. Treat
/// the `Top`/`Bottom` branches as **`UNVERIFIED`** end to end for that reason;
/// The rectangle an opaque region should cover, or `None` when the window has
/// no usable size.
///
/// Pure and separate from [`HostWindow::refresh_opaque_region`] for the reason
/// `input::keepalive_wanted` is: the interesting case is the one nobody
/// reaches by hand, and it needs no compositor to check.
///
/// The window rather than the surface, because a GTK surface carries the
/// client-side decoration shadow -- measured under sway with the window
/// floated at surface 1636x911 against window 1596x871, forty pixels in each
/// axis -- and an opaque shadow is a window that drags a stale halo and loses
/// its rounded corners.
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

/// The opaque region's rectangles, with the rounded corners left out of it.
///
/// **A single rectangle over a rounded window paints its corners black, and
/// that is what this exists to stop.** An opaque region is a promise to the
/// compositor that it need not blend those pixels. GTK draws nothing outside
/// the corner radius, so the buffer there is transparent black -- and a
/// compositor told to skip the blend shows it as what it literally is, opaque
/// black, in four little squares where the rounding should be. Reported as
/// black leaking through the corners where the title bar is not sharp.
///
/// Two overlapping bands rather than a real rounded rectangle: one inset
/// horizontally, one inset vertically. Their union is everything except the
/// corner squares, which is all the compositor needs to be told, and it costs
/// two rectangles instead of a per-row approximation of an arc.
///
/// A window too small to inset claims nothing rather than claiming a
/// degenerate band -- the same choice [`opaque_bounds`] makes for a window
/// with no size, and for the same reason.
fn corner_safe_rects(x: i32, y: i32, w: i32, h: i32, radius: i32) -> Vec<(i32, i32, i32, i32)> {
    if radius <= 0 {
        return vec![(x, y, w, h)];
    }
    if w <= radius * 2 || h <= radius * 2 {
        return Vec::new();
    }
    vec![(x + radius, y, w - radius * 2, h), (x, y + radius, w, h - radius * 2)]
}

/// Where to place the single-line `gtk::Text` overlay vertically.
///
/// **No longer takes a `multiline` flag.** It used to special-case
/// `multiline` by returning `(box_y, box_h)` unshrunk -- the box's full
/// height handed to a widget that can only ever draw one line -- because
/// every box got this widget regardless of `TextBox.MultiLine`. That was the
/// smaller of two wrong answers while there was nothing better, and it is the
/// leading suspect for a report of the editor "filling the whole window"
/// after a resize with a tall multi-line box focused: a box whose reported
/// height happened to be the whole content area, handed straight through with
/// no clamp at all. A genuinely multi-line box now gets
/// [`HostWindow::editor_multiline`] instead -- see `TextOverlay::multiline` --
/// and never calls this function, so the branch is deleted rather than kept
/// dead. [`vertical_placement_tests`] covers the arithmetic, not a live box.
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
        // **The window itself is not transparent, and must not be.**
        //
        // It was, briefly, and the result was a window nobody could see at all
        // -- not the canvas, not the header bar, not the background. Reported
        // as "its just an invisible window, i cant see it, alt tab its just
        // invisible, but its there".
        //
        // A transparent toplevel is only safe while the engine's subsurface is
        // both painting and stacked above it, and neither holds reliably today:
        // the canvas is lowered whenever a web-view dialog or the text overlay
        // is up, and there is an open bug where the engine presents one frame
        // and stops. In either state the desktop shows through and there is
        // nothing left to click, read, or even find. The drawing area alone
        // stays transparent, which is all the engine needs.
        //
        // The header bar takes the desktop's own colours -- that part of
        // 3d67e59 is worth keeping, and is what stopped the bar being drawn on
        // a transparent custom background. Its *sizing* is not: the same commit
        // shrank it to a 30px min-height with 24px controls against a
        // libadwaita default nearer 47px, which read as "the x in the title bar
        // looks off and the titlebar looks short". That is now opt-in through
        // the Appearance page rather than the only option.
        // The see-through state is a class rather than the default, and that
        // distinction is the whole lesson of 5a295e3. A permanently transparent
        // toplevel shows the desktop whenever the engine is not painting, which
        // is a window nobody can find. Transparent *only while the engine is
        // deliberately lowered* is safe, because in that state the engine is by
        // definition the thing painting the canvas.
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
        // **Keep the canvas's cursor, not a text widget's.** GTK gives text
        // widgets an I-beam, and the editor sits on a box the engine drew, so
        // hovering the box swapped the pointer for a GTK one and broke the
        // illusion that the box belongs to Roblox -- reported as "in sober ...
        // its like its part of roblox, but in ours we replace the cursor with
        // some gtk cursor when you hover over it".
        //
        // **This said `default` and the reasoning under it was wrong.** It
        // claimed "nothing else in the canvas sets a cursor, so the default
        // arrow is what the rest of the surface shows and what this must
        // match". The rest of the canvas shows *no* cursor -- Roblox draws its
        // own into the frame -- so matching an arrow is what made the system
        // pointer appear the moment a box took focus. Reported as "after using
        // a text box the system cursor appears and doesnt disappear on
        // unfocus ... it shouldnt even show the system cursor even when in the
        // text box".
        //
        // **Unlike the canvas, this one is load-bearing.** The editor's
        // rectangle is unioned *back into* the parent's input region so it can
        // be clicked, which means GDK really does own the pointer over it --
        // so a widget cursor here is consulted, and `none` is what makes
        // hovering a focused box stop spawning a pointer.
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

    /// The development control surface's `paste`: insert `text` at the
    /// caret, replacing a selection first exactly as a real Ctrl+V would.
    ///
    /// `delete_selection` then `insert_text` is not an approximation of what
    /// GTK's own paste handling does -- it is the same pair of `GtkEditable`
    /// calls that handling makes internally, so this and a real paste share
    /// an implementation rather than merely agreeing on the outcome. Both
    /// calls emit the widget's ordinary signals (`changed`, then
    /// `notify::cursor-position` from the explicit `set_position` below,
    /// needed because `insert_text`'s own cursor placement is not
    /// documented to land where its `position` out-parameter says) --
    /// synchronously, so `connect_editor_changed`'s callback has already run
    /// by the time this returns. No `editor_seeding` guard: seeding is for
    /// the engine telling the widget what it already contains, and this is
    /// the opposite direction, the same as a keystroke.
    ///
    /// Caller has checked a box has focus; this does not.
    ///
    /// **Flattens embedded newlines to spaces.** `text` comes through
    /// `input::flatten_for_field`, which deliberately keeps `\n` because the
    /// multi-line widget below wants it -- so this, the single-line widget's
    /// own insertion point, is where a newline that reaches a `gtk::Text`
    /// anyway gets turned into a space rather than trusted to whatever GTK's
    /// own filtering does. UNVERIFIED whether `gtk::Text::insert_text` would
    /// have dropped it unaided; flattening explicitly is correct either way
    /// and does not depend on finding out.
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
        // `new_size_absolute`, not `new`. `AttrSize::new` takes points and Pango
        // converts them through the context's resolution; the absolute form takes
        // device units and skips that conversion entirely. The engine's
        // `fontSize` is in the same space as the `x`, `y`, `width` and `height`
        // beside it in the same struct, and those are placed straight into the
        // widget tree without a conversion -- so the size must not get a *DPI*
        // conversion either, or the text is the only part of the spec drawn in
        // different units from the box it goes in. It may already carry a
        // *font-specific* correction by the time it gets here -- see this
        // field's own doc comment -- and that is a different adjustment for a
        // different reason: it is reconciling Roblox's own two text stacks
        // with each other, not converting between Pango's and the engine's.
        //
        // **Colour is set by the caller, size deliberately not the same way.**
        // A CSS `font-size` is scaled by the desktop's text-scaling factor
        // before it reaches Pango, so on any setup with font scaling turned up
        // -- which is most laptops -- the editor drew visibly larger than the
        // text Roblox draws in the same box when it is not focused. Reported
        // as "text gets too big when selected", and "selected" is "focused",
        // because the editor only exists while the box has focus.
        let attrs = gtk::pango::AttrList::new();
        attrs.insert(gtk::pango::AttrSize::new_size_absolute(
            (overlay.font_size.max(1.0) * gtk::pango::SCALE as f32).round() as i32,
        ));
        // **The family matters as much as the size, and was missing.** Setting
        // only the size left Pango drawing the desktop's UI font over a string
        // the engine had drawn in its own, so focusing a box changed the shape
        // and weight of every character while the height stayed right. With
        // the engine's own family registered the two renderings agree.
        //
        // The box's own family wins over the process-wide one, because a game
        // may restyle a single TextBox and the login form in the same session.
        // The process-wide family stays as the fallback and is what still
        // works when the APK's font table cannot be read at all -- losing the
        // family entirely would put the desktop UI font back, which is the
        // original bug rather than a smaller version of it.
        //
        // Weight and style ride with the family and only with the family. A
        // weight applied over Pango's own choice of face would restyle the
        // desktop font, which is a second wrong answer rather than a partial
        // right one.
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

        // **And the purpose, which masking does not imply.** GTK's own
        // documentation for `set_visibility` says so directly: "you probably
        // want to set input-purpose to password or pin to inform input
        // methods about the purpose of this widget, *in addition to* setting
        // visibility to false."
        //
        // It matters because an input method decides what to offer from the
        // purpose, not from whether glyphs are drawn. Left unset, a composing
        // IME is entitled to show a candidate window containing what is being
        // typed into a masked field, and to keep it in its own learning
        // history. Neither is visible from this side, which is why the field
        // looked fine without it.
        //
        // Set on both branches, not just the password one, because the same
        // editor widget is reused for every box the engine focuses -- a
        // password box followed by a chat box has to put this back.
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
    /// Mirrors [`Self::set_singleline_overlay`] wherever the two widgets can
    /// agree -- horizontal alignment, text seeding, fallback chrome -- and
    /// departs where `gtk::TextView` genuinely differs: font styling goes
    /// through [`Self::editor_multiline_tag`] rather than `set_attributes`
    /// (`gtk::TextView` has no such method -- see the field's own doc), the
    /// vertical rectangle is never shrunk (see [`multiline_placement`]), and
    /// there is no password masking: Roblox's own masked `textInputType`
    /// values have never been observed on a box that also reports
    /// `multiline=1`, and `gtk::TextView` has nothing built in to mask with in
    /// any case. Should a masked multi-line box ever turn up, drawing it
    /// unmasked is the same "smaller of two wrong answers" this project has
    /// taken before rather than the worse failure of drawing nothing.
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

    /// Make the window see-through so a lowered engine subsurface is visible,
    /// or opaque again when it is raised back.
    ///
    /// Paired with `set_engine_stacking`, and only meaningful together: GTK
    /// paints the window's own background across the canvas area, so declaring
    /// the region non-opaque is not enough on its own -- the pixels are still
    /// there. Measured: with the region punched but the background opaque, a
    /// lowered engine stays completely hidden.
    ///
    /// Deliberately not the default state. A toplevel that is always
    /// transparent shows the desktop through itself the moment the engine stops
    /// painting, which is the invisible window 5a295e3 had to fix. Tying it to
    /// the lowered state means it is only ever transparent while something is
    /// known to be painting underneath.
    /// A web-view dialog opened or closed.
    ///
    /// Rewrites the input region, because a modal wants the whole window and
    /// the ordinary layout gives the canvas rectangle to the engine. See
    /// [`input_region`] for why this is a different answer from the editor's.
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
    /// Called from both the things it depends on -- the canvas moving and the
    /// editor moving -- because they change at different moments and the wrong
    /// combination is silent in both directions. A canvas with no hole punched
    /// for the editor swallows every click on the text field; a hole with no
    /// editor in it drops clicks meant for the game.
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

    /// Tell the compositor that the canvas rectangle is neither opaque nor
    /// ours to click, so a lowered engine subsurface shows through it.
    ///
    /// **This is what stops the game going black while a text overlay or a web
    /// view is up.** Those lower the engine beneath the parent so GTK can draw
    /// on top; with an opaque parent the compositor is then entitled to skip
    /// painting the engine entirely, and the whole canvas goes flat. Punching
    /// the rectangle out of the opaque region is the compositor's cue that
    /// there is something underneath worth compositing.
    ///
    /// The input region is punched to match, for the same reason and in the
    /// same call: whatever is visible there should also be clickable there.
    /// Without it the parent swallows clicks aimed at a lowered canvas --
    /// measured, with an explicit region two synthetic clicks produced four
    /// `nativePassMouseButton` calls into the engine and without it zero.
    ///
    /// Called from `sync_canvas_geometry`, which already runs on every
    /// allocation change. That is deliberate: GTK recomputes its own regions
    /// when the window resizes, so a region set once at startup would be
    /// silently reverted by the first resize, and the canvas would stop taking
    /// clicks with nothing to show why.
    /// Tell the compositor which part of the parent surface is the engine's.
    ///
    /// **This is the only place the input region is written, and that is the
    /// point.** There used to be a second writer -- the editor's hole was
    /// punched by `set_text_overlay` and this function, called from
    /// `sync_canvas_geometry` on every pump tick, immediately overwrote it with
    /// a region that knew nothing about the editor. The hole existed for a few
    /// milliseconds at a time, roughly twenty times a second, so a click into
    /// the text field essentially never landed. Reported as "you cant click to
    /// move the caret ... you cant drag to select text", and it survived a
    /// first fix that corrected the hole's coordinates while leaving the
    /// overwrite in place.
    ///
    /// The opaque region is *not* the same shape and must not be: it says what
    /// GTK paints solidly, and the editor is drawn over the canvas with a
    /// transparent background, so it stays part of the cut-out.
    /// Record where the engine's canvas is, then rewrite both regions.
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
    /// **Called from the two things it depends on, and that is the whole bug
    /// this function exists to fix.** It used to live inside
    /// `set_canvas_cutout`, which runs off `sync_canvas_geometry` -- so it was
    /// rewritten only when the *geometry* changed. Lowering the canvas does not
    /// change the geometry. In an experience, where the window has been the
    /// same size for minutes, the region therefore kept the value it was given
    /// while the canvas was still on top: fully opaque. The compositor was told
    /// the parent is opaque and skipped compositing the subsurface underneath,
    /// so the window was a flat sheet of #222226 no matter what GTK painted.
    ///
    /// That is why every attempt to fix this with CSS failed. Measured: with
    /// the toplevel *and every descendant* forced transparent, the window was
    /// still that exact colour, while the engine presented at sixty frames a
    /// second and the game reappeared the instant the canvas was raised. It
    /// was never a painting problem.
    ///
    /// On the landing page it happened to work, because moving between pages
    /// resizes things often enough that a geometry sync lands soon after the
    /// lower. That is luck, and it is why this looked state-dependent.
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

    /// The region [`Self::refresh_opaque_region`] would ask the compositor to
    /// treat as opaque, computed but not yet sent.
    ///
    /// Split out so [`Self::opaque_region_rects`] can hand the exact same
    /// shape to `android::wayland::WaylandWindow::set_engine_stacking`, which
    /// sends it over the raw wire in the same commit that lowers the canvas
    /// -- see that method's own comment for why waiting on this call's GDK
    /// commit is not good enough there.
    ///
    /// `None` means "nothing to say, leave the existing region alone" (no
    /// surface yet, no canvas rectangle, or a `cairo::Region` operation
    /// failed). `Some(None)` means "say so explicitly: nothing is opaque" (an
    /// unsized window, or one too small to inset by the corner radius).
    /// `Some(Some(region))` is the ordinary answer: the window, corner-safe,
    /// with the canvas rectangle subtracted out.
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
            // **No usable window size means claim nothing, not claim everything.**
            //
            // This used to fall back to the whole surface, which is precisely
            // the shape the paragraph above exists to avoid: the surface
            // carries the client-side decoration shadow, and declaring that
            // opaque tells the compositor not to repaint behind it. The window
            // then renders with no shadow and square corners -- borderless --
            // and stays that way until something makes GDK recompute, which
            // is what alt-tabbing away and back does.
            //
            // `GtkWindow::width` reads zero while the window is unmapped, so a
            // minimise is a way to reach this with a live surface underneath.
            // Reported as exactly that: minimising leaves the window borderless
            // until you switch away and back.
            //
            // `None` is the honest region: nothing is *known* opaque, so the
            // compositor repaints everything behind and the shadow works. It
            // costs a little overdraw for as long as the window has no size,
            // which is a state that does not last.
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
    /// `None` means there is no toplevel to ask yet, which is not `Some(false)`
    /// — the caller throttles on this, and treating "not realised" as "not
    /// visible" would throttle a window during its own bring-up.
    ///
    /// `SUSPENDED` is the interesting half and it is a real protocol answer
    /// rather than a guess: `xdg_toplevel`'s `suspended` state, added in
    /// xdg-shell version 6, is the compositor saying the surface's content is
    /// not visible and the client may stop drawing it. GDK surfaces it as
    /// `GdkToplevelState::SUSPENDED`. `MINIMIZED` is included because a
    /// minimised window is not visible either and a compositor is free to
    /// report only that.
    ///
    /// **Measured on this desktop rather than taken from the protocol text** —
    /// see `looper::pump`'s `minimise` script action and the report that used
    /// it. What a compositor does for a *covered* window is its own choice and
    /// is not established here.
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

    /// Where the content slot sits inside the toplevel's surface, in surface
    /// coordinates: `(x, y, width, height)`.
    ///
    /// The offset matters and is not the widget's own allocation. A libadwaita
    /// window draws its drop shadow and resize border *inside* its
    /// `wl_surface`, so the content starts some way in from the surface's
    /// origin; `gtk_native_get_surface_transform` is that inset, and
    /// `wl_subsurface.set_position` is expressed in the parent's surface
    /// coordinates. Adding the two is the difference between the engine
    /// landing under the header bar and landing under the shadow.
    /// The physical size in millimetres of the monitor this window is on.
    ///
    /// `None` when nothing knows -- either there is no surface yet, or the
    /// compositor reports no physical size for the output, which is ordinary for
    /// virtual and remote ones and is why this is an `Option` rather than a pair
    /// of zeroes with a comment.
    ///
    /// The monitor the window is actually on rather than the first in the list:
    /// the engine uses this to reason about how large its interface is in the
    /// user's field of view, and a laptop panel beside a television are different
    /// answers to that question.
    pub fn monitor_physical_mm(&self) -> Option<(i32, i32)> {
        let surface = self.window.surface()?;
        let display = WidgetExt::display(&self.window);
        let monitor = display.monitor_at_surface(&surface)?;
        let (w, h) = (monitor.width_mm(), monitor.height_mm());
        (w > 0 && h > 0).then_some((w, h))
    }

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

    /// Ask GTK to repaint and therefore to commit the toplevel.
    ///
    /// `wl_subsurface.set_position` is double-buffered *on the parent*: it
    /// does nothing at all until the parent surface is committed, and GTK only
    /// commits when it has drawn. Moving the engine's surface without this
    /// leaves it at its old position until something unrelated happens to
    /// repaint the window, which reads as a stuck or torn canvas.
    /// Repaint the toplevel now, rather than on GTK's next frame.
    ///
    /// **Since issue #53 this is only the `CORDIAL_STACKING_GATE=off` path**,
    /// kept as the control for showing what the gate changes; the restack now
    /// waits for a committed frame through [`Self::arm_present_probe`]
    /// instead of for 40 ms. What follows describes the wait as it was, and
    /// its failure -- the timeout branch's log line is the one #53 quoted.
    ///
    /// Exists for one caller: restacking the engine's subsurface. Lowering it
    /// and turning the background transparent have to reach the compositor in
    /// the same breath, and they do not by default -- a CSS class change is
    /// honoured on GTK's next frame while the restack goes out immediately, so
    /// the compositor gets "the canvas is underneath now" together with a
    /// parent buffer that is still opaque. That is one frame of the engine
    /// hidden behind GTK's background, reported as "once you press it, roblox
    /// disappears for a frame then reappears".
    ///
    /// Best effort, and it does not pretend otherwise: GTK renders on its
    /// frame clock and nothing here can force a frame the compositor has not
    /// asked for. Queuing the draw and then running the main context gives it
    /// the opportunity, which is enough in practice and is strictly better
    /// than not trying.
    pub fn repaint_now(&self) {
        self.window.queue_draw();

        // **Wait for the paint, do not merely offer the chance of one.**
        //
        // This used to be `queue_draw(); pump();` and the doc above called it
        // best effort. `pump` runs at most 32 non-blocking main-context
        // iterations, deliberately, because it is called from inside the
        // engine's own pump and must return -- so when the context has a
        // backlog those 32 iterations are spent on *events* and the frame
        // clock never ticks inside them. `queue_draw` marks the widget dirty;
        // it does not paint it.
        //
        // That is why `set_engine_stacking`'s ordering fix stopped working
        // while a key was held. Idle, 32 iterations reach a paint easily and
        // the transparent background is on screen before the restack goes out.
        // Holding a movement key fills the context with key repeats, the paint
        // slips past the 32, the subsurface is lowered under a parent buffer
        // that is still opaque, and the engine disappears for a frame --
        // reported as the GTK background flashing when `/` opens chat, and only
        // when a movement key was down.
        //
        // Bounded by time rather than by iterations, because the thing being
        // waited for is a frame and frames are a duration. One frame at 60 Hz
        // is 16.7 ms; 40 ms allows for a couple of missed ticks and still
        // returns. This runs on a stacking change -- opening or closing a chat
        // box -- and not per frame, so the cost is a one-off pause a person
        // cannot perceive against the flash it removes.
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

        // **The 40 ms deadline used to expire silently.** Nothing checked
        // `painted` after the loop above, so a slow frame clock and a
        // genuinely broken one produced the same thing: the restack went out
        // regardless, and whether the doc comment's "one frame of flash" case
        // had actually been hit was unfalsifiable from a user's report of "a
        // second or a split millisecond" of grey. Reported on both GNOME and
        // Hyprland, which is itself a reason to suspect a paint that is
        // slower than 40 ms on some compositor rather than the ordering fix
        // above, which is compositor-agnostic.
        //
        // Logged on the timeout path only. The success path is the common
        // one -- every textbox focus and blur goes through here -- and a line
        // on every one of those would bury the rare case it is meant to
        // surface, the same reasoning `set_engine_stacking`'s own log gives
        // for staying off the per-frame path. Elapsed time on a *successful*
        // paint is still worth having when actively chasing this, so it goes
        // out under `input::text` -- already the opt-in for text-entry
        // tracing and already read by this same focus/blur path on the
        // engine side (`android_classes.cpp`'s `showKeyboard`), rather than a
        // new target for one more line in the same feature.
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
    /// begin waiting for the proof that the compositor holds the result.
    ///
    /// **This replaces waiting 40 ms in [`Self::repaint_now`] and lowering
    /// whatever happened** -- issue #53. On a KWin session GTK started a frame
    /// after every one of those timeouts and then attached nothing to the
    /// window surface for the two seconds the box stayed focused, while the
    /// restack had already gone out: the compositor kept showing the last GTK
    /// buffer, painted with the canvas above and opaque across the whole
    /// window, with the canvas now underneath it. Grey, until the box blurred.
    /// `repaint_now`'s own log line said so three times in that report and
    /// nothing acted on it.
    ///
    /// So this only *prepares* -- transparent background, both regions, a
    /// redraw request, the frame clock kept ticking -- and leaves the canvas
    /// where it is. The caller polls [`Self::present_probe_committed`] and
    /// restacks only when that says a frame painted after this call has
    /// reached the compositor, or calls [`Self::disarm_present_probe`] if it
    /// never does. While waiting the canvas is still on top and covering, so
    /// the transparency cannot show.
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
    /// **`after-paint` is not that, and this used to be exactly that.** The
    /// frame clock emits it once GTK has finished with a frame, including a
    /// frame whose render was skipped: GDK sends the frame's window-geometry,
    /// opaque-region, frame-callback and presentation-feedback requests before
    /// GSK decides whether there is anything to draw, and in #53's log a frame
    /// of exactly that shape went out and no `attach` followed. GTK had
    /// "painted" and the compositor had been given nothing.
    ///
    /// What cannot happen without a commit is the compositor *presenting* the
    /// frame, and GDK records that: a frame's timings gain a presentation time
    /// only when `wp_presentation_feedback.presented` arrives. Nothing else
    /// resolves it while the caller sends no parent commit of its own, which
    /// is why the lowering, whose commit would do so, waits for this.
    ///
    /// With `presentation_reported` false -- the compositor has no
    /// `wp_presentation`, so GDK never asks -- the timings can say nothing and
    /// `after-paint` is all there is; that is the weaker old answer, used only
    /// there.
    ///
    /// INFERRED: that a frame with a presentation time necessarily attached a
    /// buffer. It follows from the protocol (feedback is delivered for a
    /// commit, and GDK's GL path commits by attaching), and it matches
    /// #53's log, where the feedback for the stalled frame was delivered only
    /// after Cordial's own commit.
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

    pub fn queue_commit(&self) {
        self.window.queue_draw();
    }

    /// Fullscreen the window from code, so the configure path can be exercised
    /// without a click.
    ///
    /// **This said "TEMPORARY INSTRUMENTATION -- not for commit" for several
    /// releases while being committed**, on the one window definition ADR-011
    /// makes shared between the shell and the runtime. It is not temporary, and
    /// a doc comment lying about its own status costs more than no comment: the
    /// next person to read it either deletes something load-bearing or learns
    /// to disregard the markers that do mean it.
    ///
    /// Why it cannot be replaced by clicking the real control. Fullscreening is
    /// how `dispatch_configure` and the swapchain recreate behind it get
    /// exercised, and a test cannot press Cordial's own fullscreen button:
    /// every compositor-level injection route — `XTestFake*`, `ydotool`,
    /// `wlr-virtual-keyboard`, the RemoteDesktop portal — lands on whatever has
    /// focus, which is the developer's session, and has already hijacked their
    /// cursor once mid-session. ADR-011 is Wayland, which has no
    /// window-targeted injection to fall back on. Asking GTK directly is what
    /// remains.
    ///
    /// Reached through `android::wayland::instr_set_fullscreen`, from
    /// `looper::pump`'s `CORDIAL_SCRIPT` timeline and from the probes under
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
/// Pure, and separated out so it can be tested, because the bug it had was
/// invisible from every direction. `content` and `editor` arrive in two
/// different coordinate spaces -- `content` is already in surface coordinates,
/// `editor` is in the content area's, which is what `gtk::Fixed::move_` and the
/// engine's own `NativeTextBoxInfo` both use. Unioning the editor in without
/// offsetting it drew the editor in exactly the right place and punched the
/// hole for it a header bar's height too high, so the text was visible and
/// unclickable, and nothing about either the code or the screen said why.
///
/// `surface` is the whole surface including any CSD shadow, and is widened to
/// cover the content if a configure has left it briefly smaller -- a region
/// that does not reach the canvas would clip the hole rather than the chrome.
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
    // **A web-view dialog wants the whole window, so the hole is not punched
    // at all.** An `AdwDialog` draws inside this toplevel and is centred over
    // the canvas, so with the usual cut-out its buttons sit in the rectangle
    // that belongs to the engine -- and every click on them goes to the
    // subsurface instead of to GTK. Reported as "I cant click on the webview's
    // items".
    //
    // Not the same answer as the editor below, and the difference is the point.
    // The editor is a widget on one TextBox and the rest of the canvas is still
    // the game's, so it punches itself back in as a rectangle. A dialog is
    // modal: nothing behind it should take a click while it is up, which is
    // also exactly what `wayland::pointer::dialog_in_front` already enforces on the
    // forwarding side. Claiming the whole surface says the same thing to the
    // compositor.
    //
    // **The other way round was tried first and was much worse.** 07564e2 gave
    // the *canvas* an empty input region instead, which does not hand the click
    // to the parent -- it says no surface here wants it, and with this hole
    // already punched in the parent nothing else claimed it either, so clicks
    // fell through Cordial's window and raised whatever was behind. Reverted in
    // 73c74eb.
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

/// How tall the strip of window that keeps the host surface visible is, given
/// whether the header bar is showing.
///
/// **Zero while the header bar is up, one pixel when it is not.** The engine's
/// subsurface is opaque and, with no header bar, exactly as large as the window,
/// so the compositor sees the GTK surface behind it as fully covered. A
/// compositor sends no frame callbacks and no presentation feedback to a surface
/// nobody can see (wlroots: `wl_surface.leave`, then silence), GDK's frame clock
/// waits on a callback before it paints again, and the gate in
/// [`cordial_host_core::stacking_gate`] -- which lowers the canvas only once GTK has
/// presented a frame -- waits for ever. Measured in a nested sway: the same
/// binary lowers the canvas in 20 ms with a header bar and never does in
/// fullscreen, or tiled with the title bar set to Hidden. One pixel of the
/// window left uncovered is all the compositor needs to count it visible.
/// ADR-056.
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

    /// Roblox's three `TextXAlignment` ordinals, both ways: the value this
    /// project has actually measured (`Left`, on every box so far) must not
    /// move, and `Right`/`Center` must land on the fractions `Editable`
    /// documents -- `1.0` and `0.5` -- rather than on whatever the match arm
    /// order happens to produce.
    ///
    /// **`1`/`2` swapped here on 2026-09-26.** This test asserted
    /// `gtk_xalign(1) == 0.5` (Center) and `gtk_xalign(2) == 1.0` (Right)
    /// until then, which is Roblox's enum in alphabetical rather than actual
    /// order -- see `gtk_xalign`'s own doc comment for the two published
    /// references this is corrected against. Nothing caught the old values
    /// being wrong because they were exactly as internally consistent as the
    /// right ones: a test asserting a match arm against itself proves the
    /// arm was copied correctly, not that the ordinal it names is the right
    /// one, and only Roblox's own documentation says which is which.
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
