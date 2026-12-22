//! Where the engine's `openWindow` goes: an in-app web view, or the browser.

/// Install what an `openWindow` message is handed to.
///
/// Called from the GTK thread. The engine can publish from any of its own, so each
/// closure goes back to the GTK thread itself.
///
/// The twin below, for a build without the `webview` feature, says why nothing renders
/// in the application.
#[cfg(feature = "webview")]
pub(crate) fn install_webview_presenter() {
    cordial_runtime::webview::set_presenter(|request| {
        gtk4::glib::MainContext::default().invoke(move || {
            let Some(window) = cordial_runtime::android::wayland::current() else {
                tracing::warn!(
                    target: "webview",
                    "presenter ran with no Wayland host window open; nothing to attach \
                     the web window to"
                );
                return;
            };
            // Read here and not in `on_open_window`, whose thread may not be safe to
            // block on a Secret Service round trip.
            let cookie = cordial_runtime::webview::roblox_session_cookie(&cordial_runtime::profile::active());
            let app_storage =
                cordial_runtime::profile::engine_data().join("files/appData/LocalStorage/appStorage.json");
            let theme = cordial_runtime::webview::page_theme(&std::fs::read_to_string(app_storage).unwrap_or_default());
            let shell_request = cordial_runtime::webview::to_shell_request(&request, cookie, theme);
            match cordial_window::webview::open(window.window(), &shell_request) {
                Some(dialog) => {
                    tracing::debug!(target: "webview", "presented an openWindow request");
                    // The engine's subsurface sits above the host window's own content, where
                    // an `AdwDialog` draws, so the canvas is lowered while a dialog is up.
                    // `connect_closed` is the one signal every dismissal reaches. It also has
                    // to tell the engine, which blanks its drawing when it opens a window and
                    // stays blank until it hears of the close (`report_window_closed`).
                    use libadwaita::prelude::AdwDialogExt;
                    window.webview_dialog_opened();
                    let host = window;
                    dialog.connect_closed(move |_| {
                        host.webview_dialog_closed();
                        cordial_runtime::webview::report_window_closed();
                    });
                }
                None => tracing::warn!(
                    target: "webview",
                    "openWindow request was refused by policy before it could be presented"
                ),
            }
        });
    });
    // The other direction: a command the page issues, back into the engine. Here because
    // `cordial-runtime` depends on `cordial-window` and not the reverse, so only this binary
    // sees both.
    cordial_window::webview::set_bridge_sink(cordial_runtime::webview::forward_bridge_message);

    // `on_close_window` cannot reach the shell's dialog, for the same reason, and can
    // arrive on any thread.
    cordial_runtime::webview::set_close_handler(|| {
        gtk4::glib::MainContext::default().invoke(|| {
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

/// Without an embedded web view, send the engine's `openWindow` to the user's browser
/// instead of dropping it. Only in this build: some of these windows are sign-in and
/// checkout flows that expect to come back.
///
/// The URL comes from Lua through the engine. `urlopen` refuses anything but http and
/// https, and the address is not logged because it can carry credentials.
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
