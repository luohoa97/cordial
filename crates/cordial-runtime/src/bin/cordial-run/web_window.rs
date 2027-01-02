//! Where the engine's `openWindow` goes: an in-app web view, or the browser.
//!
//! What keeps a web window from opening is logged under `window`, which log reports
//! have (ADR-101), and not under `webview`, whose lines name hosts and paths. So such
//! a line names none.

/// Said under the login screen after a check refused someone who held its button.
/// It must not promise that the other way works: it can ask for a check too.
#[cfg(feature = "webview")]
const SIGN_IN_REFUSED: &str = "Roblox's check did not let you through. You can try Quick Sign-in on the login screen, \
     with a device where you are already signed in.";

/// Said instead of opening a web window where that would end the game. The same
/// caution about the other way in applies.
#[cfg(feature = "webview")]
const NO_SANDBOX: &str = "Your system blocks the sandbox Roblox's web pages need, as Ubuntu 24.04 does. \
     Cordial's Flatpak or .deb can open them. To sign in, you can try Quick Sign-in.";

/// Install what an `openWindow` message is handed to. Called from the GTK thread;
/// the engine may publish from any, so each closure hops back.
#[cfg(feature = "webview")]
pub(crate) fn install_webview_presenter() {
    cordial_runtime::webview::set_presenter(|request| {
        // Queued and not `MainContext::invoke`, which runs at once on the GTK thread:
        // published from there, the cookies would be read back out of the engine from
        // inside its own call.
        gtk4::glib::idle_add_once(move || {
            let Some(host) = Host::current() else {
                tracing::warn!(target: "window", "there is no game window to open the web window over");
                return;
            };
            if cordial_host_core::web_sandbox::refused() {
                tracing::warn!(target: "window", "no web window opened: bubblewrap, which WebKitGTK needs, does not work here");
                cordial_runtime::webview::report_window_closed();
                host.notice(NO_SANDBOX);
                return;
            }
            // Read here and not in `on_open_window`: this is the looper thread, which may
            // read the engine's jar and wait for a Secret Service round trip.
            let cookies = cordial_runtime::webview::roblox_cookies(&cordial_runtime::profile::active());
            if cordial_runtime::web_cookies::belong_to_another(cookies.0.is_some()) {
                cordial_window::webview::forget_cookies();
            }
            let app_storage =
                cordial_runtime::profile::engine_data().join("files/appData/LocalStorage/appStorage.json");
            let theme = cordial_runtime::webview::page_theme(&std::fs::read_to_string(app_storage).unwrap_or_default());
            let shell_request = cordial_runtime::webview::to_shell_request(&request, cookies, theme);
            let fullscreen = host.is_x11_fullscreen();
            match host.open(&shell_request) {
                Some(dialog) => {
                    tracing::debug!(target: "webview", "presented an openWindow request");
                    // Every dismissal must also tell the engine, which stays blank
                    // until then (`report_window_closed`).
                    use libadwaita::prelude::AdwDialogExt;
                    host.opened();
                    dialog.connect_closed(move |_| {
                        host.closed(fullscreen);
                        cordial_runtime::webview::report_window_closed();
                        if cordial_window::webview::take_sign_in_refused() {
                            tracing::info!(target: "webview", "the check was not passed; naming Quick Sign-in in the game window");
                            host.notice(SIGN_IN_REFUSED);
                        }
                    });
                }
                None => tracing::warn!(
                    target: "window",
                    "openWindow request was refused by policy before it could be presented"
                ),
            }
        });
    });
    cordial_window::webview::keep_cookies_in(cordial_window::webview::CookieStore {
        load: cordial_runtime::web_cookies::load,
        save: cordial_runtime::web_cookies::save,
        forget: cordial_runtime::web_cookies::forget,
    });
    // The other direction: a command the page issues, back into the engine. Here because
    // `cordial-runtime` depends on `cordial-window` and not the reverse, so only this binary
    // sees both.
    cordial_window::webview::set_bridge_sink(cordial_runtime::webview::forward_bridge_message);

    // `on_close_window` cannot reach the shell's dialog, for the same reason, and can
    // arrive on any thread. Queued like the open above, or it could overtake one.
    cordial_runtime::webview::set_close_handler(|| {
        gtk4::glib::idle_add_once(|| {
            cordial_window::webview::close_current();
        });
    });
    tracing::debug!(target: "webview", "presenter installed; an openWindow request will now be attached to the host window");

    // Said at startup, because by the first `openWindow` this reads as a broken button.
    if Host::current().is_none() {
        tracing::warn!(
            target: "window",
            "GTK is not running on X11 (see the text editor's line above), so no web window can \
             open: a sign-in check, Robux and other Roblox pages will do nothing"
        );
    }
}

/// The game window a web window opens over.
#[cfg(feature = "webview")]
#[derive(Clone, Copy)]
enum Host {
    Wayland(&'static cordial_runtime::android::wayland::WaylandWindow),
    /// The game's X11 window. GTK is up there only if the text editor is.
    X11(std::ffi::c_ulong),
}

#[cfg(feature = "webview")]
impl Host {
    fn current() -> Option<Self> {
        use cordial_runtime::android::{wayland, x11, x11_text};
        wayland::current()
            .map(Self::Wayland)
            .or_else(|| x11::current().filter(|_| x11_text::available()).map(|w| Self::X11(w.egl_native_window())))
    }

    fn open(self, request: &cordial_window::webview::WindowRequest) -> Option<libadwaita::Dialog> {
        match self {
            Self::Wayland(window) => cordial_window::webview::open(window.dialog_parent(), request),
            Self::X11(window) => cordial_window::webview::open_over(window, request),
        }
    }

    /// On Wayland the engine's subsurface is lowered while a dialog is up.
    fn opened(self) {
        match self {
            Self::Wayland(window) => window.webview_dialog_opened(),
            Self::X11(_) => cordial_runtime::android::x11_text::web_window_opened(),
        }
    }

    /// Read before opening: i3 ends the game's fullscreen when the web window
    /// takes the focus.
    fn is_x11_fullscreen(self) -> bool {
        matches!(self, Self::X11(_))
            && cordial_runtime::android::x11::current().is_some_and(|game| game.is_fullscreen())
    }

    fn closed(self, was_fullscreen: bool) {
        match self {
            Self::Wayland(window) => window.webview_dialog_closed(),
            Self::X11(_) => {
                cordial_runtime::android::x11_text::web_window_closed();
                if was_fullscreen && let Some(game) = cordial_runtime::android::x11::current() {
                    game.set_fullscreen(true);
                }
            }
        }
    }

    fn notice(self, text: &str) {
        match self {
            Self::Wayland(window) => window.notice(text),
            Self::X11(window) => cordial_window::webview::notice_over(window, text),
        }
    }
}

/// Without a web view, open the engine's `openWindow` in the user's browser.
/// `urlopen` allows only http and https, and the URL is not logged since it can
/// carry credentials.
#[cfg(not(feature = "webview"))]
pub(crate) fn install_webview_presenter() {
    tracing::info!(
        target: "webview",
        "built without the `webview` feature (needs webkitgtk6.0-devel); \
         openWindow will open in your browser instead of an in-app window -- see \
         `just build toolbox` for the embedded one"
    );
    cordial_runtime::webview::set_presenter(|request| match cordial_plugins::urlopen::open(&request.url) {
        Ok(()) => tracing::info!(target: "webview", "openWindow handed to the browser"),
        Err(e) => {
            tracing::warn!(target: "window", "openWindow could not be opened in the browser");
            tracing::warn!(target: "webview", "openWindow could not be opened: {e}");
        }
    });
    // There is no dialog to close: `openWindow` went to a browser this process has no
    // handle to.
    cordial_runtime::webview::set_close_handler(|| {
        tracing::info!(
            target: "webview",
            "closeWindow arrived, but this build has no in-app window to close -- \
             openWindow already went to your browser"
        );
    });
}
