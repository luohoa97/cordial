//! Where the engine's `openWindow` goes: an in-app web view, or the browser.

/// Said under the login screen after a check refused someone who held its button.
/// It must not promise that the other way works: it can ask for a check too.
#[cfg(feature = "webview")]
const SIGN_IN_REFUSED: &str = "Roblox's check did not let you through. You can try Quick Sign-in on the login screen, \
     with a device where you are already signed in.";

/// Install what an `openWindow` message is handed to. Called from the GTK thread;
/// the engine may publish from any, so each closure hops back.
#[cfg(feature = "webview")]
pub(crate) fn install_webview_presenter() {
    cordial_runtime::webview::set_presenter(|request| {
        // Queued and not `MainContext::invoke`, which runs at once on the GTK thread:
        // published from there, the cookies would be read back out of the engine from
        // inside its own call.
        gtk4::glib::idle_add_once(move || {
            let Some(window) = cordial_runtime::android::wayland::current() else {
                tracing::warn!(
                    target: "webview",
                    "presenter ran with no Wayland host window open; nothing to attach \
                     the web window to"
                );
                return;
            };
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
            match cordial_window::webview::open(window.window(), &shell_request) {
                Some(dialog) => {
                    tracing::debug!(target: "webview", "presented an openWindow request");
                    // Lower the engine's subsurface while a dialog is up. Every
                    // dismissal must also tell the engine, which stays blank until
                    // then (`report_window_closed`).
                    use libadwaita::prelude::AdwDialogExt;
                    window.webview_dialog_opened();
                    let host = window;
                    dialog.connect_closed(move |_| {
                        host.webview_dialog_closed();
                        cordial_runtime::webview::report_window_closed();
                        if cordial_window::webview::take_sign_in_refused() {
                            tracing::info!(target: "webview", "the check was not passed; naming Quick Sign-in in the game window");
                            host.notice(SIGN_IN_REFUSED);
                        }
                    });
                }
                None => tracing::warn!(
                    target: "webview",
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

    // Said at startup: on X11 there is no host window to attach a dialog to, and by the
    // first `openWindow` this reads as a broken button.
    if cordial_runtime::android::wayland::current().is_none() {
        tracing::warn!(
            target: "webview",
            "there is no Wayland host window, so nothing can be attached \
             to and every openWindow (Join, sign-in, Robux) will be dropped. This run is on the \
             X11 backend -- either CORDIAL_X11 is set, there is no WAYLAND_DISPLAY to use, or this is \
             inside gamescope, whose Wayland server cannot host the engine's surface. \
             Web views need the Wayland backend."
        );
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
        Err(e) => tracing::warn!(target: "webview", "openWindow could not be opened: {e}"),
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
