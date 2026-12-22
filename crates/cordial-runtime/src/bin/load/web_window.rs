//! Where the engine's `openWindow` goes: an in-app web view, or the browser.

/// Install what `cordial_runtime::webview::on_open_window` hands a parsed
/// request to, so an `openWindow` message actually opens something instead of
/// only being logged.
///
/// Called once, right after `webview::arm`, from the same thread that owns
/// GTK's `MainContext` -- the looper thread, which is where every other GTK
/// call this file makes already happens. That matters for *this* call, the
/// one that registers the closure, but not for the closure's own body: the
/// engine can publish `openWindow` from any of its own threads (see
/// `webview::on_open_window`'s doc), so the closure re-enters the GTK thread
/// itself on every call, via `MainContext::default().invoke`, rather than
/// assuming it is already there.
///
/// `#[cfg(feature = "webview")]` because the closure's body ends in
/// `cordial_shell::webview::open`, an actual `WebKitWebView` -- see that
/// feature's own comment in `Cargo.toml`. The `#[cfg(not(...))]` twin below
/// keeps the call site at the top of this function unconditional and says
/// plainly, once, why nothing will render: a build without the feature must
/// not silently swallow every `openWindow` with no explanation, which is
/// exactly the failure this whole module exists to end.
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
            // Fetched here, on the GTK thread, right before it is needed --
            // not inside `on_open_window`, which runs on a thread this crate
            // has never established is safe to block on a Secret Service
            // round trip. See `webview::roblox_session_cookie`'s own doc.
            let cookie = cordial_runtime::webview::roblox_session_cookie(&cordial_runtime::profile::active());
            let app_storage =
                cordial_runtime::profile::engine_data().join("files/appData/LocalStorage/appStorage.json");
            let theme = cordial_runtime::webview::page_theme(&std::fs::read_to_string(app_storage).unwrap_or_default());
            let shell_request = cordial_runtime::webview::to_shell_request(&request, cookie, theme);
            match cordial_shell::webview::open(window.window(), &shell_request) {
                Some(dialog) => {
                    tracing::debug!(target: "webview", "presented an openWindow request");
                    // The engine's subsurface sits above the host window's
                    // own content by default (see
                    // `android::wayland`'s module doc, "A web-view dialog is
                    // invisible by default, and this is why"), and an
                    // `AdwDialog` draws into that same content -- so without
                    // this the dialog just opened is real and correctly
                    // rendered and the engine is compositing over every pixel
                    // of it. `webview_dialog_opened` lowers the canvas for as
                    // long as this dialog (or any other) is up;
                    // `connect_closed` is libadwaita's own notification that
                    // it no longer is, which is the only reliable place to
                    // raise the canvas back -- there is no `close_request` on
                    // `AdwDialog` this presenter forces, so this is the one
                    // path every dismissal (button, gesture, `closeWindow`)
                    // actually takes.
                    //
                    // Raising the subsurface is necessary and not sufficient
                    // -- reported live, after the stacking fix landed: the
                    // engine blanks its own drawing when it opens a window,
                    // expecting to be covered, and nothing was telling it the
                    // cover was gone, so it stayed blank under a correctly-
                    // stacked, now-visible canvas. `report_window_closed`
                    // is that missing half -- see its own doc for the bus id
                    // this publishes and why that choice is `INFERRED`. Both
                    // calls belong in the same signal for the same reason:
                    // one dismissal path, so the stacking fix and the report
                    // to the engine cannot drift apart and one outlive the
                    // other.
                    use libadwaita::prelude::AdwDialogExt;
                    window.webview_dialog_opened();
                    // **Nothing here touches the cursor any more.** This used
                    // to ask GDK for a `default` on the toplevel, because
                    // Cordial hid the cursor itself from `pointer_enter` and
                    // there was no other way to get one back over a dialog.
                    // The canvas widget now carries `none` and the dialog is
                    // not one of its descendants, so GTK gives it an ordinary
                    // cursor without being asked -- see
                    // `host_window::canvas_cursor`.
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
    // The other direction. `set_presenter` above carries the engine's
    // `openWindow` out to a dialog; this carries a command the page issues
    // back in. It is installed here, rather than beside `webview::arm`, for
    // the reason `cordial_shell::webview::set_bridge_sink`'s doc gives:
    // `cordial-runtime` depends on `cordial-shell` and not the reverse, so
    // this binary is the only place that can see both halves at once.
    //
    // Without it the shell's handler has nowhere to send an approved message
    // and says so on every one -- which is the state the maintainer was
    // looking at when Join navigated instead of joining.
    cordial_shell::webview::set_bridge_sink(cordial_runtime::webview::forward_bridge_message);

    // The close counterpart: `cordial_runtime::webview::on_close_window`
    // cannot touch `cordial_shell`'s `AdwDialog` directly (see that crate's
    // dependency direction, noted beside `set_bridge_sink` above), so this
    // hands it a closure that can. Re-enters the GTK thread for the same
    // reason the presenter itself does -- `close-window` can arrive on
    // whichever thread the engine published from, same as `openWindow`.
    cordial_runtime::webview::set_close_handler(|| {
        gtk4::glib::MainContext::default().invoke(|| {
            cordial_shell::webview::close_current();
        });
    });
    tracing::debug!(target: "webview", "presenter installed; an openWindow request will now be attached to the host window");

    // Said here, at startup, rather than left for the first `openWindow` to
    // discover. The presenter attaches an `AdwDialog` to the GTK host window,
    // and that window only exists on the Wayland backend. On X11 there is no
    // host window to attach to, so every openWindow the engine ever sends is
    // dropped.
    //
    // This is a much narrower case than it was an hour ago, and the history is
    // the reason the warning stays. `android::backend()` used to require an
    // opt-in `CORDIAL_WAYLAND=1`, which `launch.rs` set and a hand-run
    // `cordial-run` did not -- so the invocation AGENTS.md documents defaulted
    // to a backend where the entire web view feature was inert, while the same
    // build launched through `just dev` had it. Running that command and
    // reading "presenter ran with no Wayland host window open" as a bug in the
    // presenter is what cost the time; the presenter was fine and the backend
    // was X11. `backend()` now prefers Wayland whenever `WAYLAND_DISPLAY` is
    // set, so the only ways left to be here are a genuinely display-less host
    // or an explicit `CORDIAL_X11=1` -- both of which someone chose, and
    // neither of which should silently cost them Join.
    //
    // A line at the point of failure is not enough on its own: it names
    // Wayland rather than naming X11, it arrives only once a user has already
    // pressed something, and by then it reads as the button being broken.
    // AGENTS.md's rule against a stub that lies applies to a diagnostic too --
    // reporting the gap up front is what keeps it findable.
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

/// Without an embedded web view, send the engine's `openWindow` to the user's
/// browser instead of dropping it.
///
/// **This used to install nothing at all.** It printed a line saying an
/// `openWindow` would be "parsed and logged but nothing will be shown", and
/// that is exactly what happened: the engine asked for a window, the request
/// was parsed, and it went in the bin. From the outside that is a link that
/// does nothing, which is how it was reported -- "clicking a link on sober
/// takes you to a website via xdg open, on cordial it doesnt".
///
/// Handing it to the browser is strictly better than dropping it and is what
/// the user is asking for by clicking. It is deliberately *only* the
/// no-web-view build: where a real web view exists the engine gets the
/// in-application window it asked for, because some of these are sign-in and
/// checkout flows that expect to come back.
///
/// Same gate as `Linking.openURL` and for the same reason -- the URL comes
/// from the engine, which got it from Lua. `urlopen` refuses anything that is
/// not http or https, and the address is never logged because it can carry
/// credentials in its query string.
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
    // There is no dialog for a `closeWindow` message to close -- `openWindow`
    // went to the user's own browser, a tab this process has no handle to and
    // no business closing. Said plainly rather than left silent, the same
    // reason the presenter above prints instead of just opening.
    cordial_runtime::webview::set_close_handler(|| {
        tracing::info!(
            target: "webview",
            "closeWindow arrived, but this build has no in-app window to close -- \
             openWindow already went to your browser"
        );
    });
}
