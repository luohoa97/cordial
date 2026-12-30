//! Which pages a web window may go to, and the windows a page opens itself.

use super::report::report;
use super::{
    empty_once_closed, install_console_log, offer_reload, present_with_size, register_bridge, wire_bridge_messages,
    Host,
};
use crate::webview_policy;
use adw::prelude::*;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::glib;
use webkit6::prelude::*;

/// Refuse `decision` and say so. The path too, which tells `about:srcdoc` from
/// `about:blank#...`; `loggable_path` drops query and fragment. Of a `data:`
/// address only the scheme, the rest being the document.
fn refuse(decision: &webkit6::PolicyDecision, what: &str, uri: &str) {
    let verdict = webview_policy::evaluate(uri);
    let path = if verdict.scheme == "data" { "(its content)".into() } else { webview_policy::loggable_path(uri) };
    report(|r| r.blocked += 1);
    tracing::warn!(
        target: "webview",
        "blocked {what} to scheme {} host {} path {path}",
        verdict.scheme,
        verdict.host,
    );
    decision.ignore();
}

/// Approve or refuse a navigation or new-window request against
/// [`webview_policy::evaluate`], on every view, popups included.
/// `NewWindowAction` is checked here too so that a refused popup logs. `INFERRED`,
/// from WebKit's documentation: an unanswered decision defaults to `use`.
///
/// A navigation does not say which frame it is for, and its response does. So the
/// addresses only a frame may have pass the first and are refused at the second
/// when they turn out to be the page itself. Nothing has been fetched by then:
/// they hold their own content.
pub(super) fn install_navigation_policy(view: &webkit6::WebView) {
    view.connect_decide_policy(|_, decision, kind| {
        if let Some(resp) = decision.downcast_ref::<webkit6::ResponsePolicyDecision>() {
            let uri = resp.response().and_then(|r| r.uri()).map(|u| u.to_string()).unwrap_or_default();
            // Logged only under the nav probe: a join that reads a launcher
            // URL's response would otherwise leave no trace.
            if nav_probe_enabled() {
                let (uri, status) = (probed(&uri), resp.response().map(|r| r.status_code()));
                tracing::info!(
                    target: "webview",
                    "nav probe (CORDIAL_WEBVIEW_NAV_PROBE=1): decide-policy Response \
                     uri={uri} status={status:?}"
                );
            }
            if resp.is_main_frame_main_resource() && webview_policy::allowed_in_a_frame(&uri) {
                refuse(decision, "showing as the page itself", &uri);
                return true;
            }
            return false;
        }
        if kind != webkit6::PolicyDecisionType::NavigationAction && kind != webkit6::PolicyDecisionType::NewWindowAction
        {
            return false;
        }
        let Some(nav) = decision.downcast_ref::<webkit6::NavigationPolicyDecision>() else {
            return false;
        };
        let uri = nav
            .navigation_action()
            .and_then(|a| a.request())
            .and_then(|r| r.uri())
            .map(|u| u.to_string())
            .unwrap_or_default();
        let new_window = kind == webkit6::PolicyDecisionType::NewWindowAction;
        if webview_policy::evaluate(&uri).allowed || (!new_window && webview_policy::allowed_in_a_frame(&uri)) {
            // Allowed navigations are logged only under the nav probe, being
            // mostly noise; refusals below are always logged.
            if nav_probe_enabled() {
                let uri = probed(&uri);
                tracing::info!(
                    target: "webview",
                    "nav probe (CORDIAL_WEBVIEW_NAV_PROBE=1): decide-policy {kind:?} \
                     ALLOWED uri={uri}"
                );
            }
            decision.use_();
        } else {
            refuse(decision, if new_window { "opening a new window" } else { "navigation" }, &uri);
        }
        true
    });
}

/// `CORDIAL_WEBVIEW_NAV_PROBE=1` (issue #40): print every `load-changed` URI and
/// every subresource request with how it ended, to see where a click goes when
/// it does not use the bridge. A `blocked navigation` line tells a refused
/// custom scheme from one WebKit dropped before `decide-policy`, which prints
/// nothing. [`install_navigation_policy`] carries the `decide-policy` half.
/// Changes no behaviour.
fn nav_probe_enabled() -> bool {
    std::env::var_os("CORDIAL_WEBVIEW_NAV_PROBE").is_some()
}

/// `uri` as the probe prints it. Its logs are made to be shared, and an address can
/// hold a ticket.
fn probed(uri: &str) -> String {
    let policy = webview_policy::evaluate(uri);
    format!("{}://{}{}", policy.scheme, policy.host, webview_policy::loggable_path(uri))
}

pub(super) fn install_nav_probe(view: &webkit6::WebView) {
    if !nav_probe_enabled() {
        return;
    }
    // Checks that this view uses the `WebContext` the scheme handlers are on,
    // so "no scheme request" means the page never tried. Compared by pointer.
    match (view.web_context(), webkit6::WebContext::default()) {
        (Some(a), Some(b)) => {
            use glib::translate::ToGlibPtr;
            let same = ToGlibPtr::<*mut webkit6::ffi::WebKitWebContext>::to_glib_none(&a).0
                == ToGlibPtr::<*mut webkit6::ffi::WebKitWebContext>::to_glib_none(&b).0;
            tracing::info!(
                target: "webview",
                "nav probe (CORDIAL_WEBVIEW_NAV_PROBE=1): this view's WebContext is \
                 {} the default one the scheme handlers are registered on",
                if same { "the same as" } else { "DIFFERENT FROM" }
            );
        }
        (view_ctx, default_ctx) => tracing::info!(
            target: "webview",
            "nav probe (CORDIAL_WEBVIEW_NAV_PROBE=1): WebContext check inconclusive \
             (view has one: {}, default exists: {})",
            view_ctx.is_some(),
            default_ctx.is_some()
        ),
    }
    view.connect_load_changed(|v, event| {
        let uri = v.uri().map(|u| probed(&u)).unwrap_or_default();
        tracing::info!(
            target: "webview",
            "nav probe (CORDIAL_WEBVIEW_NAV_PROBE=1): load-changed {event:?} uri={uri}"
        );
    });
    // Capture `uri` per request: WebKit reuses the `WebResource` across a
    // redirect and updates its `uri`, which would report only the final one.
    view.connect_resource_load_started(|_v, resource, request| {
        let uri = request.uri().map(|u| probed(&u)).unwrap_or_default();
        tracing::info!(
            target: "webview",
            "nav probe (CORDIAL_WEBVIEW_NAV_PROBE=1): resource-load-started uri={uri}"
        );
        resource.connect_finished({
            let uri = uri.clone();
            move |r| {
                let status = r.response().map(|resp| resp.status_code());
                tracing::info!(
                    target: "webview",
                    "nav probe (CORDIAL_WEBVIEW_NAV_PROBE=1): resource finished \
                     uri={uri} status={status:?}"
                );
            }
        });
        resource.connect_failed(move |_r, err| {
            tracing::info!(
                target: "webview",
                "nav probe (CORDIAL_WEBVIEW_NAV_PROBE=1): resource FAILED uri={uri} \
                 error={err}"
            );
        });
    });
    install_scheme_probe();
}

/// Register `roblox`/`roblox-player` on the default `WebContext`, which every
/// view here shares, so a launch handed off by protocol URL (as the desktop site
/// does) is logged even if it never reaches `decide-policy`.
///
/// `finish_error` at once: there is nothing to load, and an unfinished request
/// would leave its requester waiting.
///
/// Once per process: registering a scheme twice on one `WebContext` is untested.
fn install_scheme_probe() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let Some(ctx) = webkit6::WebContext::default() else {
            tracing::warn!(
                target: "webview",
                "nav probe (CORDIAL_WEBVIEW_NAV_PROBE=1): no default WebContext, \
                 cannot register roblox/roblox-player scheme handlers"
            );
            return;
        };
        for scheme in ["roblox", "roblox-player"] {
            ctx.register_uri_scheme(scheme, |request| {
                let uri = request.uri().map(|u| probed(&u)).unwrap_or_default();
                tracing::info!(
                    target: "webview",
                    "nav probe (CORDIAL_WEBVIEW_NAV_PROBE=1): scheme request uri={uri}"
                );
                let mut err = glib::Error::new(
                    gtk4::gio::IOErrorEnum::Failed,
                    "Cordial's nav probe observed this request; it is not actually handled",
                );
                request.finish_error(&mut err);
            });
        }
        tracing::info!(
            target: "webview",
            "nav probe (CORDIAL_WEBVIEW_NAV_PROBE=1): registered scheme handlers for \
             roblox, roblox-player"
        );
    });
}

/// Answer WebKit's `create` signal (`window.open()`, `target="_blank"`), which
/// otherwise builds and logs nothing. A popup needs the same bridge and policy.
/// Modelled on mocktail's `OnCreatePopup`/`CreateSurface`
/// (`third_party/mocktail-webview/mocktail_webview_helper.cc`, Apache-2.0).
/// `chrome_parent` is what [`super::open_on`] presents against.
pub(super) fn install_popup_handling(view: &webkit6::WebView, chrome_parent: Host, user_agent: Option<String>) {
    view.connect_create(move |parent_view, action| {
        let uri = action.request().and_then(|r| r.uri()).map(|u| u.to_string()).unwrap_or_default();
        let verdict = webview_policy::evaluate(&uri);
        tracing::info!(
            target: "webview",
            "the page asked to open a new window (host {}, scheme {}); {}",
            verdict.host,
            verdict.scheme,
            if verdict.allowed { "creating one" } else { "refusing" },
        );
        if !verdict.allowed {
            return None;
        }
        Some(create_popup_view(parent_view, chrome_parent.clone(), user_agent.clone()).upcast())
    });
}

/// Build the view, dialog and bridge for a popup, presented on `ready-to-show`
/// since the view has not navigated or been sized yet (as mocktail does).
///
/// `related_view`, not a fresh `NetworkSession`: a popup must share the parent's
/// cookie jar for sign-in or payment. The user agent is set explicitly, since
/// inheritance is unmeasured.
fn create_popup_view(
    parent_view: &webkit6::WebView,
    chrome_parent: Host,
    user_agent: Option<String>,
) -> webkit6::WebView {
    let user_content = webkit6::UserContentManager::new();
    register_bridge(&user_content);

    // No `settings` construct property, unlike [`super::open`]: mocktail applies them
    // afterwards for related views, and the combination is untried here.
    let view = webkit6::WebView::builder()
        .related_view(parent_view)
        .user_content_manager(&user_content)
        .hexpand(true)
        .vexpand(true)
        .build();
    // Fully qualified: GTK's `WidgetExt::settings` makes a bare call ambiguous.
    if let Some(settings) = webkit6::prelude::WebViewExt::settings(&view) {
        settings.set_enable_developer_extras(false);
        if let Some(ua) = &user_agent {
            settings.set_user_agent(Some(ua));
        }
    }
    install_console_log(&user_content);

    wire_bridge_messages(&user_content, &view);
    install_navigation_policy(&view);
    install_nav_probe(&view);
    install_popup_handling(&view, chrome_parent.clone(), user_agent);

    let header = adw::HeaderBar::new();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&view));

    let dialog = adw::Dialog::new();
    dialog.set_child(Some(&toolbar));
    dialog.set_content_width(900);
    dialog.set_content_height(700);

    offer_reload(&view, &toolbar, &dialog);

    // WebKit never drops the reference its `create` signal returns
    // (`webkitWebViewCreateNewPage`, 2.54), so the view would outlive the
    // window. Dropping it here instead would be one too many the day WebKit
    // does.
    let kept = view.downgrade();
    empty_once_closed(&dialog, move || {
        if let Some(view) = kept.upgrade() {
            // SAFETY: it is out of its window, and no handler or timer here
            // holds a pop-up's view, so nothing uses it after this.
            unsafe { view.run_dispose() };
        }
    });

    // Held only until it is presented, after which the window owns it. The view
    // is inside the dialog, so a handler on the view that kept it for longer
    // would keep both, and the web process, after closing.
    let unpresented = std::cell::RefCell::new(Some(dialog.clone()));
    let opener = parent_view.downgrade();
    view.connect_ready_to_show(move |v| {
        let Some(dialog) = unpresented.borrow_mut().take() else { return };
        let host = webview_policy::evaluate(&v.uri().map(|u| u.to_string()).unwrap_or_default()).host;
        header.set_title_widget(Some(&adw::WindowTitle::new(&host, "")));
        dialog.set_title(&host);
        present_with_size(&dialog, &chrome_parent);
        // Closing the page raises the game again, over a pop-up left behind.
        let opener =
            opener.upgrade().and_then(|v| v.ancestor(adw::Dialog::static_type())).and_downcast::<adw::Dialog>();
        if let Some(opener) = opener {
            let popup = dialog.downgrade();
            opener.connect_closed(move |_| {
                if let Some(popup) = popup.upgrade() {
                    popup.close();
                }
            });
        }
    });
    // The counterpart to `create`: a page calling `window.close()` on itself.
    // Closing the dialog rather than leaving an unresponsive window up with
    // nothing left in it to show anything.
    {
        let dialog = dialog.downgrade();
        // `AdwDialog::close` returns whether it accepted the request, which
        // `connect_close`'s own signature has no room for -- WebKit's `close`
        // signal wants a plain reaction, not a verdict.
        view.connect_close(move |_| {
            if let Some(dialog) = dialog.upgrade() {
                let _ = dialog.close();
            }
        });
    }

    view
}
