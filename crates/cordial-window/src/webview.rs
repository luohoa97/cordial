//! The in-experience web window, as a dialog attached to the client. Roblox keeps
//! a browser inside itself (account settings, buying Robux, sign-in and more), and
//! without it those buttons do nothing.
//!
//! Informed by mocktail's implementation, Copyright 2026 komaruworld, Apache-2.0;
//! see `NOTICE` and `third_party/mocktail-webview/`. The security rules are theirs
//! and live in [`crate::webview_policy`]; the window is Cordial's own. Apache-2.0
//! section 4(b): a derived work, saying so.
//!
//! An `AdwDialog` draws inside the parent's surface, and the engine's canvas is a
//! subsurface *above* it (ADR-011), so the canvas must be lowered while a dialog
//! from [`open`] is up (`webview_dialog_opened`/`closed` in `cordial-runtime`'s
//! `android/wayland/placement.rs`). Why in-process and a dialog:
//! `docs/analysis/webview-surface.md` section 5.
//!
//! **Every bridge message is origin-checked**, since this is where a user signs in
//! and pays: each navigation passes [`crate::webview_policy::evaluate`], and each
//! message is checked against the page's *current* address. Only the page itself
//! can send one, never a frame inside it ([`BRIDGE_WORLD`]). Popups get the same
//! registration and checks ([`install_popup_handling`]).

use adw::prelude::*;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::glib;
use webkit6::prelude::*;

pub use crate::web_session::{forget as forget_cookies, keep_cookies_in, CookieStore};
use crate::{web_session, webview_captcha, webview_policy};
use cordial_webview_core::report::{bump, check_outcome, check_provider, counted, Counts, Hold, Refusals};

mod scripts;
mod report;
mod navigation;
use scripts::{bridge_shim, bridge_relay, press_probe_script};
use report::{report, install_window_report, finish_window_report};
use navigation::{install_navigation_policy, install_nav_probe, install_popup_handling};

/// The bridge's message handler, and the method the page calls on
/// `window.__globalRobloxAndroidBridge__`. mocktail registers the iOS app's
/// `RobloxWKHybrid` as well; no page has been seen to ask for it, and a page can
/// only reach it through the `window.webkit` that [`BRIDGE_WORLD`] keeps away.
const BRIDGE_EXECUTE_ROBLOX: &str = "executeRoblox";

/// The script world the bridge's handlers are registered in.
///
/// WebKit offers a handler to every frame of the world it is registered in, and
/// `script-message-received` does not say which frame sent a message, so in the
/// page's own world a third-party frame could post a command and be judged by the
/// address of the page around it. Nothing but [`bridge_relay`] runs in this world,
/// and it runs in the top frame only.
const BRIDGE_WORLD: &str = "cordial-bridge";

/// Cordial's own third handler, not part of Roblox's contract. Registered only
/// under [`bridge_probe_enabled`], for the shim's probe to report through.
const BRIDGE_PROBE: &str = "cordialBridgeProbe";

/// `CORDIAL_WEBVIEW_BRIDGE_PROBE=1`: report through [`BRIDGE_PROBE`] what the
/// page's JS reaches for: thrown errors, and property reads, including missing
/// ones, on `window.webkit.messageHandlers` and
/// `window.__globalRobloxAndroidBridge__`. Off by default.
fn bridge_probe_enabled() -> bool {
    std::env::var_os("CORDIAL_WEBVIEW_BRIDGE_PROBE").is_some()
}

/// A fourth handler name, for [`hybrid_launch_enabled`]'s own status
/// reporting -- independent of [`BRIDGE_PROBE`] because this ships on by
/// default and must report even with every diagnostic switch off.
const HYBRID_LAUNCH_LOG: &str = "cordialHybridLaunchLog";

/// The escape hatch. On by default since issue #40/#34's fix (below); set
/// this to turn it back off rather than the other way around, because the
/// default is now the behaviour, not the diagnostic.
const HYBRID_LAUNCH_DISABLE_VAR: &str = "CORDIAL_WEBVIEW_DISABLE_HYBRID_LAUNCH";

/// Intercept `Roblox.Hybrid.Game.launchGame`, on unless
/// [`HYBRID_LAUNCH_DISABLE_VAR`] is set (#40, #34: the Servers list's Join did
/// nothing). `Roblox.Hybrid` is the *page's own* object, so [`bridge_shim`] wraps
/// it: the original still runs, and the payload is also posted through
/// `executeRoblox` and on to `deeplink::publish_hybrid_game_launch`. Private
/// servers are untested. See `docs/analysis/app-bridge.md` section 9.
fn hybrid_launch_enabled() -> bool {
    std::env::var_os(HYBRID_LAUNCH_DISABLE_VAR).is_none()
}

/// Where a bridge message goes once it passes
/// [`webview_policy::bridge_message_acceptable`] for the page's *current* address.
/// A callback because `cordial-runtime` depends on this crate; `bin/load/`'s
/// `install_webview_presenter` installs it.
type BridgeSink = dyn Fn(&str) + Send + Sync;
static BRIDGE_SINK: std::sync::OnceLock<std::sync::Arc<BridgeSink>> = std::sync::OnceLock::new();

/// Close the open web window as a user would, so `closed` still runs
/// `bin/load/`'s canvas raise and `report_window_closed`. GTK main thread only
/// (re-enter via `glib::MainContext::default().invoke`). Returns `false`, and logs
/// why, when nothing was open or the dialog declined.
pub fn close_current() -> bool {
    let dialog = CURRENT_DIALOG.with_borrow(Option::clone);
    match dialog {
        Some(dialog) => {
            let accepted = dialog.close();
            if !accepted {
                tracing::warn!(target: "webview", "close_current: the open dialog did not accept the close request");
            }
            accepted
        }
        None => {
            tracing::debug!(target: "webview", "close_current: no web window is currently open");
            false
        }
    }
}

/// A one-word JS type name for the rejection log. Never the value, which may be
/// whatever the page and the engine are mid-conversation about.
fn describe_value_shape(value: &webkit6::javascriptcore::Value) -> &'static str {
    if value.is_undefined() {
        "undefined"
    } else if value.is_null() {
        "null"
    } else if value.is_boolean() {
        "a boolean"
    } else if value.is_number() {
        "a number"
    } else if value.is_string() {
        "a string"
    } else if value.is_array() {
        "an array"
    } else if value.is_function() {
        "a function"
    } else if value.is_object() {
        "an object"
    } else {
        "an unrecognised JS value"
    }
}

fn forward_script_message(view: &webkit6::WebView, value: &webkit6::javascriptcore::Value) {
    // The command is the object's whole JSON, as in mocktail.
    let command = value.is_object().then(|| value.to_json(0).map(|s| s.to_string())).flatten();
    // Log the JS type, never the value. This tells a malformed message apart from
    // the silence of an unanswered popup.
    let Some(command) = command.filter(|command| !command.is_empty()) else {
        tracing::warn!(
            target: "webview",
            "rejected a malformed {BRIDGE_EXECUTE_ROBLOX} bridge command (arrived as {})",
            describe_value_shape(value),
        );
        return;
    };

    let current_uri = view.uri().map(|u| u.to_string()).unwrap_or_default();
    let verdict = webview_policy::evaluate(&current_uri);
    if let Err(reason) = webview_policy::bridge_message_acceptable(&verdict, command.len()) {
        tracing::warn!(target: "webview", "rejected a bridge message (host {}): {reason}", verdict.host);
        return;
    }
    // Named, not quoted, so a report says what the page asked for even without
    // `bridge` tracing; a stalled sign-in otherwise looks like a silent page
    // (#83).
    let described = webview_policy::describe_command(&command).unwrap_or_else(|| "(not a hybrid command)".into());
    tracing::debug!(target: "webview", "bridge command {described} ({} bytes)", command.len());
    report(|r| bump(&mut r.bridge, described));
    match BRIDGE_SINK.get() {
        Some(sink) => sink(&command),
        None => tracing::warn!(
            target: "webview",
            "a bridge message passed policy (host {}, {} bytes), but no sink is \
             installed to forward it -- see set_bridge_sink's doc",
            verdict.host,
            command.len()
        ),
    }
    acknowledge_captcha_event(view, &command);
}

/// Answer a security-check page's `CaptchaShown`/`CaptchaSuccess` and close the
/// window once the user has passed (see [`webview_captcha`]). The page waits for
/// its `callbackID` to be answered in the page itself, or stays on "Verification
/// complete" for ever (#83).
///
/// **The page answering `true` is what closes the window**, not a `CaptchaSuccess`
/// arriving.
fn acknowledge_captcha_event(view: &webkit6::WebView, command: &str) {
    let Some(event) = webview_captcha::parse_captcha_event(command) else {
        return;
    };
    let name = event.kind.name();
    let Some(script) = webview_captcha::callback_script(&event.callback_id) else {
        tracing::warn!(target: "webview", "{name} arrived with no callback id; there is nothing to answer");
        return;
    };
    let kind = event.kind;
    view.evaluate_javascript(&script, None, None, gtk4::gio::Cancellable::NONE, move |result| {
        let answered = matches!(&result, Ok(value) if value.is_boolean() && value.to_boolean());
        match &result {
            Ok(_) => tracing::debug!(target: "webview", "{name} answered: {answered}"),
            Err(e) => tracing::warn!(target: "webview", "{name} could not be answered: {e}"),
        }
        if answered && kind == webview_captcha::CaptchaEventKind::Success {
            close_current();
        }
    });
}

/// Install the sink [`open`] forwards approved messages to. Only the first call
/// takes effect (see `cordial_runtime::webview::set_presenter`).
pub fn set_bridge_sink(f: impl Fn(&str) + Send + Sync + 'static) {
    if BRIDGE_SINK.set(std::sync::Arc::new(f)).is_err() {
        tracing::warn!(target: "webview", "set_bridge_sink called twice; keeping the first sink installed");
    }
}

/// How the engine asked for the window to look. Field names match the protocol's
/// own keys (`hideHeader`, `showDomainAsTitle`).
#[derive(Debug, Clone, Default)]
pub struct WindowRequest {
    pub url: String,
    pub title: Option<String>,
    pub hide_header: bool,
    pub show_domain_as_title: bool,
    pub back_button_visible: bool,
    /// A validated `.ROBLOSECURITY` to seed the cookie jar with before the first load,
    /// or `None` to open signed out. The runtime owns the live jar and validates the
    /// value (`cordial_runtime::webview::extract_roblosecurity`) before it can reach a
    /// `Set-Cookie` header.
    pub roblox_session_cookie: Option<String>,
    /// Name, value and `HttpOnly` of the engine's cookies that name this device, so
    /// the page does not make up its own
    /// (`cordial_runtime::webview::extract_device_cookies`).
    pub device_cookies: Vec<(&'static str, String, bool)>,
    /// `dark`, `light` or `system`, for the site's own `RBXThemeOverride`
    /// cookie. The site otherwise keeps its theme in local storage, which this
    /// window starts without, so every page opened light whatever Roblox used.
    pub theme: Option<&'static str>,
    /// The `User-Agent`, or `None` for WebKitGTK's default, under which roblox.com
    /// serves the desktop site. From `cordial_runtime::webview::user_agent`.
    pub user_agent: Option<String>,
}

/// The `User-Agent` WebKitGTK gives itself here: this system, and its own version.
/// Asked for rather than written down, so that an updated WebKitGTK stays right.
pub fn browser_user_agent() -> String {
    webkit6::Settings::new().user_agent().unwrap_or_default().into()
}

/// Present `dialog`, and give the window it may get of its own a size to report.
///
/// Where the compositor draws the title bar (KWin) the host is a plain
/// `gtk::Window`, and `AdwDialog` then opens a separate window with no default
/// size. WebKitGTK answers `outerWidth` and `outerHeight` with the default size,
/// so every page was told its browser window is 0 by 0.
fn present_with_size(dialog: &adw::Dialog, parent: &impl IsA<gtk4::Widget>) {
    dialog.present(Some(parent));
    let window = dialog.root().and_downcast::<gtk4::Window>();
    if let Some(window) = window.filter(|w| w.default_width() <= 0 || w.default_height() <= 0) {
        window.set_default_size(dialog.content_width(), dialog.content_height());
    }
}

/// Give GTK the font resolution it takes for granted, 96, where the desktop
/// published none. WebKitGTK 2.54 then uses the monitor's size in millimetres
/// instead, for every page but the first: `devicePixelRatio` was 0.26 on a
/// headless Weston and 282 on a KWin without a monitor, which looks blank.
fn set_missing_font_dpi() {
    if let Some(settings) = gtk4::Settings::default().filter(|s| s.gtk_xft_dpi() <= 0) {
        settings.set_gtk_xft_dpi(96 * 1024);
    }
}

/// Open a web window for `request`, attached to `parent`. Returns the dialog for a
/// later `closeWindow` or `mutateWindow`. A URL the policy refuses opens nothing
/// and says so, so it cannot look as though nobody was listening.
pub fn open(parent: &(impl IsA<gtk4::Widget> + Clone), request: &WindowRequest) -> Option<adw::Dialog> {
    let policy = webview_policy::evaluate(&request.url);
    if !policy.allowed {
        tracing::warn!(
            target: "webview",
            "refused to open {} (scheme {}, host {})",
            webview_policy::loggable_path(&request.url),
            policy.scheme,
            policy.host,
        );
        return None;
    }

    let network_session = web_session::session(request.roblox_session_cookie.as_deref());
    let set = |name: &str, value: &str, http_only: bool| {
        let mut cookie = webkit6::soup::Cookie::new(name, value, ".roblox.com", "/", -1);
        cookie.set_secure(true);
        cookie.set_http_only(http_only);
        web_session::add_cookie(&network_session, cookie);
    };
    if let Some(login) = &request.roblox_session_cookie {
        set(".ROBLOSECURITY", login, true);
    }
    for &(name, ref value, http_only) in &request.device_cookies {
        set(name, value, http_only);
    }
    if let Some(theme) = request.theme {
        // Not `HttpOnly`: the page's own script is what reads it.
        set("RBXThemeOverride", theme, false);
    }

    // The context every web window shares. Left alone with no language to give it.
    let languages = page_languages(&glib::language_names());
    if let Some(context) = webkit6::WebContext::default().filter(|_| !languages.is_empty()) {
        context.set_preferred_languages(&languages.iter().map(String::as_str).collect::<Vec<_>>());
    }

    // Registered whatever `policy` said about the opening url: each message is
    // checked against the address it arrives from. Shared with popups
    // ([`register_bridge`]).
    let user_content = webkit6::UserContentManager::new();
    register_bridge(&user_content);

    // The User-Agent (see [`WindowRequest::user_agent`]) goes on a `Settings`
    // handed to the builder, not set on the view afterwards, so that the first
    // navigation already carries it.
    let settings = webkit6::Settings::new();
    settings.set_enable_developer_extras(false);
    if let Some(ua) = &request.user_agent {
        settings.set_user_agent(Some(ua));
    }
    install_console_log(&user_content);

    set_missing_font_dpi();
    let view = webkit6::WebView::builder()
        .network_session(&network_session)
        .user_content_manager(&user_content)
        .settings(&settings)
        .hexpand(true)
        .vexpand(true)
        .build();

    // [`set_bridge_sink`] is the receiver. A message that fails policy, or arrives
    // with no sink installed, is reported rather than dropped: a page that believes
    // its command was delivered when nothing received it would be a lie.
    wire_bridge_messages(&user_content, &view);

    // The policy is applied again on every navigation, not just the first. A
    // page that is allowed to load may redirect, and the address that matters
    // for the bridge is wherever it ended up rather than where it started.
    install_navigation_policy(&view);
    install_nav_probe(&view);
    install_window_report(&view, request.roblox_session_cookie.is_some());

    // `window.open()` and `target="_blank"` build nothing unless `create` is
    // answered. `Clone::clone(parent)`, because `parent.clone()` would copy
    // the reference rather than the widget.
    install_popup_handling(&view, Clone::clone(parent).upcast(), request.user_agent.clone());

    // roblox.com decides from the User-Agent whether it runs inside an app,
    // and as a desktop site nothing it does reaches the engine (#83). Log
    // `Roblox.Hybrid.Bridge.isNative` for every window, a couple of seconds
    // after loading because the page builds `Roblox.Hybrid` late.
    view.connect_load_changed(|v, event| {
        if event != webkit6::LoadEvent::Finished {
            return;
        }
        let view = v.clone();
        glib::timeout_add_local_once(std::time::Duration::from_secs(2), move || {
            const ASK: &str = "(window.Roblox && Roblox.Hybrid && Roblox.Hybrid.Bridge) \
                ? String(Roblox.Hybrid.Bridge.isNative) : 'no Roblox.Hybrid.Bridge on this page'";
            view.evaluate_javascript(ASK, None, None, gtk4::gio::Cancellable::NONE, |r| match r {
                Ok(value) => tracing::debug!(
                    target: "webview",
                    "the page's hybrid bridge is native: {}",
                    value.to_str()
                ),
                Err(e) => tracing::warn!(target: "webview", "could not ask the page whether its bridge is native: {e}"),
            });
        });
    });

    // Ask once per process whether this WebKitGTK has WebAuthn: without it a
    // passkey account fails sign-in with a silent exception
    // (`docs/analysis/webview-surface.md` section 9).
    //
    // Do not polyfill `navigator.credentials.get`: the page would believe an
    // authenticator had refused.
    view.connect_load_changed(|v, event| {
        if event != webkit6::LoadEvent::Finished {
            return;
        }
        static PROBED: std::sync::Once = std::sync::Once::new();
        PROBED.call_once(|| {
            // Types and a boolean only: this page is usually the sign-in page.
            const PROBE: &str = "[typeof PublicKeyCredential, typeof navigator.credentials, \
                String(window.isSecureContext)].join(' ')";
            // A named script world, so a page's own `window.PublicKeyCredential`
            // cannot fake a capability the build lacks.
            const WORLD: &str = "cordial-capability-probe";
            v.evaluate_javascript(PROBE, Some(WORLD), None, gtk4::gio::Cancellable::NONE, |r| match r {
                Ok(value) => {
                    let answer = value.to_str();
                    if answer.starts_with("undefined") {
                        tracing::info!(
                            target: "webview",
                            "this WebKitGTK build has no WebAuthn \
                             (PublicKeyCredential/navigator.credentials/isSecureContext = \
                             {answer}) -- a passkey sign-in cannot complete in this window; \
                             see docs/analysis/webview-surface.md section 9"
                        );
                    } else {
                        tracing::debug!(target: "webview", "WebAuthn is present in this build ({answer})");
                    }
                }
                Err(e) => tracing::warn!(target: "webview", "could not ask the page about WebAuthn: {e}"),
            });

            // `CORDIAL_WEBVIEW_BRIDGE_TEST=1`: make the page call the bridge, to
            // check the JS-to-engine path without a signed-in click; success logs
            // `forwarded a bridge message`. `=hybrid` instead calls the page's own
            // `Roblox.Hybrid.Navigation.navigateToFeature`, which tests whether it
            // believes it is in an app (#83); `=1` passes under any User-Agent.
            if let Some(mode) = std::env::var_os("CORDIAL_WEBVIEW_BRIDGE_TEST") {
                const SELF_TEST: &str = r#"(() => {
  const bridge = window.__globalRobloxAndroidBridge__;
  if (!bridge || typeof bridge.executeRoblox !== "function") { return "no bridge on this page"; }
  bridge.executeRoblox(JSON.stringify({ cordial: "bridge-self-test" }));
  return "called";
})()"#;
                const HYBRID_TEST: &str = r#"(() => {
  const nav = window.Roblox && Roblox.Hybrid && Roblox.Hybrid.Navigation;
  if (!nav || typeof nav.navigateToFeature !== "function") { return "no Roblox.Hybrid.Navigation on this page"; }
  nav.navigateToFeature({ feature: "CaptchaShown" }, () => {});
  return "called the page's own navigateToFeature";
})()"#;
                let hybrid = mode == "hybrid";
                let view = v.clone();
                let run = move || {
                    view.evaluate_javascript(
                        if hybrid { HYBRID_TEST } else { SELF_TEST },
                        None,
                        None,
                        gtk4::gio::Cancellable::NONE,
                        |r| match r {
                            Ok(value) => tracing::info!(
                                target: "webview",
                                "bridge self-test: {} (a `forwarded a bridge message` \
                                 line below is the round trip; its absence is the finding)",
                                value.to_str()
                            ),
                            Err(e) => tracing::warn!(target: "webview", "bridge self-test could not run: {e}"),
                        },
                    );
                };
                if hybrid {
                    glib::timeout_add_local_once(std::time::Duration::from_secs(3), run);
                } else {
                    run();
                }
            }

            // `CORDIAL_WEBVIEW_CLICK_PROBE=1`: click the Servers list's Join (#40),
            // to tell a touch-only handler from a page that never calls the bridge.
            //
            // **Keep the scoping**: only a leaf reading exactly "Join" under "of N
            // people max", since a looser match would click promotional or paid
            // "Join" buttons. The rows load late, so Rust retries five times, 1.5 s
            // apart.
            if std::env::var_os("CORDIAL_WEBVIEW_CLICK_PROBE").is_some() {
                const CLICK_PROBE: &str = r#"(() => {
  const candidates = Array.from(document.querySelectorAll("*")).filter((el) => {
    return el.children.length === 0 && (el.textContent || "").trim() === "Join";
  });
  for (const el of candidates) {
    let node = el, onCard = false;
    for (let i = 0; i < 6 && node; i++, node = node.parentElement) {
      if (/of\s+\d+\s+people max/i.test(node.textContent || "")) { onCard = true; break; }
    }
    if (onCard) {
      el.click();
      return "clicked a server-row Join element";
    }
  }
  return `no server-row Join element found yet (${candidates.length} bare "Join" text node(s) on the page)`;
})()"#;
                // Retries are scheduled from inside the completion callback, or one
                // could click Join again after a success.
                fn tick(v: webkit6::WebView, attempts_left: u32) {
                    v.evaluate_javascript(CLICK_PROBE, None, None, gtk4::gio::Cancellable::NONE, {
                        let v = v.clone();
                        move |r| {
                            let found = matches!(&r, Ok(value) if value.to_str().starts_with("clicked"));
                            match &r {
                                Ok(value) => tracing::info!(
                                    target: "webview",
                                    "click probe (CORDIAL_WEBVIEW_CLICK_PROBE=1): {}",
                                    value.to_str()
                                ),
                                Err(e) => tracing::warn!(target: "webview", "click probe could not run: {e}"),
                            }
                            if found || r.is_err() {
                                return;
                            }
                            if attempts_left == 0 {
                                tracing::warn!(
                                    target: "webview",
                                    "click probe: giving up after 5 attempts over ~7.5s"
                                );
                                return;
                            }
                            glib::timeout_add_local_once(std::time::Duration::from_millis(1500), move || {
                                tick(v, attempts_left - 1)
                            });
                        }
                    });
                }
                tick(v.clone(), 4);
            }
        });
    });

    let header = adw::HeaderBar::new();
    // `showDomainAsTitle` exists because a user in a payment flow needs to be
    // able to see who they are actually talking to. When the engine asks for it,
    // the host wins over whatever title the page would like to call itself.
    let title =
        cordial_webview_core::dialog_title(request.show_domain_as_title, request.title.as_deref(), &policy.host);
    header.set_title_widget(Some(&adw::WindowTitle::new(&title, "")));
    header.set_visible(!request.hide_header);
    header.set_show_start_title_buttons(request.back_button_visible);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&view));

    let dialog = adw::Dialog::new();
    dialog.set_child(Some(&toolbar));
    dialog.set_content_width(900);
    dialog.set_content_height(700);
    dialog.set_title(&title);

    empty_once_closed(&dialog, || ());
    offer_reload(&view, &toolbar, &dialog);

    if policy.privileged_bridge_allowed && webview_captcha::is_check_path(&webview_policy::loggable_path(&request.url))
    {
        explain_a_missing_check(&view, &toolbar, request.roblox_session_cookie.is_some());
    }

    view.load_uri(&request.url);
    present_with_size(&dialog, parent);

    // For [`close_current`]. `closed` untracks it only if it is still this
    // dialog, so an older one's late signal does not erase a newer one.
    CURRENT_DIALOG.set(Some(dialog.clone()));
    // The dialog is the signal's argument and never a capture: a handler that
    // holds its own object keeps the dialog, the view and the page's web
    // process alive after the window has closed.
    dialog.connect_closed(|closed| {
        finish_window_report();
        CURRENT_DIALOG.with_borrow_mut(|slot| {
            if slot.as_ref() == Some(closed) {
                *slot = None;
            }
        });
    });

    Some(dialog)
}

/// The languages a page is told, from glib's list of the desktop's: each language
/// the person chose, in their order, and after a regional one its plain form.
///
/// WebKitGTK reads only `LC_MESSAGES`. It ignored a `LANGUAGE` list, so somebody
/// whose desktop speaks French over an English locale got English pages, and it
/// offered `en-CA` alone where a site may only have `en`.
///
/// This is what `Accept-Language` lists. A script sees the first and no more, which
/// is WebKit's choice in every window it makes.
fn page_languages<S: AsRef<str>>(names: &[S]) -> Vec<String> {
    let mut languages: Vec<String> = Vec::new();
    for name in names.iter().map(AsRef::as_ref) {
        // Each also comes with its encoding and variant, and `C` ends the list. A
        // stray colon in `LANGUAGE` makes an empty one.
        if name.contains(['.', '@']) || matches!(name, "" | "C" | "POSIX") {
            continue;
        }
        let language = name.replace('_', "-");
        if !languages.contains(&language) {
            languages.push(language);
        }
    }
    languages
}

/// A check that leads to a page Roblox does not have cannot be finished, and
/// Roblox's own error page offers only Back and Home, which both leave the
/// person in a small browser instead of the login screen. Say what happened
/// instead. The engine is told when the window closes, as for any check.
fn explain_a_missing_check(view: &webkit6::WebView, toolbar: &adw::ToolbarView, signed_in: bool) {
    let toolbar = toolbar.downgrade();
    view.connect_load_changed(move |view, event| {
        let status = || view.main_resource().and_then(|page| page.response()).map(|answer| answer.status_code());
        if event != webkit6::LoadEvent::Committed || status() != Some(404) {
            return;
        }
        tracing::warn!(target: "webview", "the security check led to a page that does not exist; saying so in its window");
        let mut text = "Roblox's security check led to a page that does not exist (error 404), \
                        so it cannot be finished here."
            .to_string();
        if !signed_in {
            text += " You can close this window and try Quick Sign-in on the login screen, \
                     with a device where you are already signed in.";
        }
        let page = adw::StatusPage::builder()
            .icon_name("dialog-warning-symbolic")
            .title("The Check Cannot Be Finished")
            .description(text)
            .build();
        // Not from inside the view's own signal, which this ends the view of.
        let toolbar = toolbar.clone();
        glib::idle_add_local_once(move || {
            if let Some(toolbar) = toolbar.upgrade() {
                toolbar.set_content(Some(&page));
            }
        });
    });
}

/// Say in its window that a page's process ended, and offer the page again.
///
/// Never reloaded unasked: a sign-in link may work once, and a page that always
/// crashes would reload for ever. The view is out of the window meanwhile, so it
/// gets no focus and no input.
fn offer_reload(view: &webkit6::WebView, toolbar: &adw::ToolbarView, dialog: &adw::Dialog) {
    let closed = std::rc::Rc::new(std::cell::Cell::new(false));
    dialog.connect_closed({
        let closed = closed.clone();
        move |_| closed.set(true)
    });
    let (toolbar, dialog) = (toolbar.downgrade(), dialog.downgrade());
    view.connect_web_process_terminated(move |view, _| {
        // Only over the page: not in a closing window, nor over another message.
        let Some(toolbar) =
            toolbar.upgrade().filter(|t| !closed.get() && t.content().as_ref() == Some(view.upcast_ref()))
        else {
            return;
        };
        // The last page that arrived. `load_uri` asks for it with a GET, where
        // `reload` might send a form again.
        let address = view.back_forward_list().and_then(|list| list.current_item()).and_then(|item| item.uri());
        let address = address.or_else(|| view.uri());

        let reload = gtk4::Button::with_label("Reload");
        reload.add_css_class("suggested-action");
        reload.add_css_class("pill");
        let close = gtk4::Button::with_label("Close");
        close.add_css_class("pill");
        let buttons = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        buttons.set_halign(gtk4::Align::Center);
        buttons.append(&close);
        buttons.append(&reload);
        let page = adw::StatusPage::builder()
            .icon_name("dialog-error-symbolic")
            .title("This page stopped working")
            .child(&buttons)
            .build();

        reload.connect_clicked({
            let (view, toolbar) = (view.clone(), toolbar.downgrade());
            move |_| {
                let Some(toolbar) = toolbar.upgrade() else { return };
                toolbar.set_content(Some(&view));
                if let Some(address) = &address {
                    view.load_uri(address);
                }
                view.grab_focus();
            }
        });
        close.connect_clicked({
            let dialog = dialog.clone();
            move |_| {
                if let Some(dialog) = dialog.upgrade() {
                    dialog.close();
                }
            }
        });
        toolbar.set_content(Some(&page));
        reload.grab_focus();
    });
}

/// Take the page out of a closed web window, then run `after`. On Fedora 44 (GTK
/// 4.22, libadwaita 1.9) a dialog's contents outlive it, web process included.
/// Not from `closed`, which precedes the closing animation, nor from unmap, where
/// removing the focused widget makes GTK keep the empty dialog.
fn empty_once_closed(dialog: &adw::Dialog, after: impl Fn() + Clone + 'static) {
    dialog.connect_closed(move |closed| {
        let after = after.clone();
        closed.connect_unmap(move |gone| {
            let (gone, after) = (gone.clone(), after.clone());
            glib::idle_add_local_once(move || {
                gone.set_child(None::<&gtk4::Widget>);
                after();
            });
        });
    });
}

/// `CORDIAL_WEBVIEW_CONSOLE_LOG=1`: log what every frame of the page writes to its
/// console, the errors nothing caught, and what its own content policy refused
/// (#40). Off by default because it can carry whatever the user was doing.
///
/// WebKit has a setting for this, and it prints nothing for a session kept in
/// memory, which every window here has. So a script passes it on, which means
/// the page's `console` functions are not WebKit's own while this is on: do not
/// judge a security check by a run with it.
fn install_console_log(user_content: &webkit6::UserContentManager) {
    const HANDLER: &str = "cordialConsole";
    const SCRIPT: &str = r#"(() => {
  const handler = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.cordialConsole;
  if (!handler) { return; }
  const words = (value) => {
    if (typeof value === "string") { return value; }
    if (value instanceof Error) { return `${value} ${value.stack}`; }
    return JSON.stringify(value) || String(value);
  };
  const tell = (kind, values) => {
    try { handler.postMessage(`${kind} at ${location.host || location.protocol}: ${values.map(words).join(" ")}`); }
    catch (_) { /* never the reason the page breaks */ }
  };
  for (const kind of ["debug", "log", "info", "warn", "error"]) {
    const original = console[kind];
    console[kind] = function (...values) { tell(kind, values); return original.apply(this, values); };
  }
  addEventListener("error", (e) => tell("uncaught", [e.error || e.message]));
  addEventListener("unhandledrejection", (e) => tell("unhandled rejection", [e.reason]));
  document.addEventListener("securitypolicyviolation", (e) => tell("refused by the page's policy", [e.violatedDirective, e.blockedURI]));
})()"#;
    if std::env::var_os("CORDIAL_WEBVIEW_CONSOLE_LOG").is_none() {
        return;
    }
    // Quoted, so that a page cannot write a line of its own into the log, and cut
    // here because a page can call the handler without the script.
    user_content.connect_script_message_received(Some(HANDLER), |_manager, value| {
        let said: String = value.to_str().chars().take(4096).collect();
        tracing::info!(target: "webview", "page console (CORDIAL_WEBVIEW_CONSOLE_LOG=1): {said:?}");
    });
    if !user_content.register_script_message_handler(HANDLER, None) {
        tracing::warn!(target: "webview", "could not register the {HANDLER} diagnostic handler");
    }
    user_content.add_script(&webkit6::UserScript::new(
        SCRIPT,
        webkit6::UserContentInjectedFrames::AllFrames,
        webkit6::UserScriptInjectionTime::Start,
        &[],
        &[],
    ));
}

/// `CORDIAL_WEBVIEW_PRESS_PROBE=1`: count the press events reaching the page, for
/// a press-and-hold check that does not respond (#293). Zero counts means the
/// input never arrived; a `pointerdown` with no `touchstart` points at a
/// touch-only challenge.
fn press_probe_enabled() -> bool {
    std::env::var_os("CORDIAL_WEBVIEW_PRESS_PROBE").is_some()
}

const PRESS_PROBE: &str = "cordialPressProbe";

/// Register the bridge handlers and inject [`bridge_shim`] and [`bridge_relay`].
/// Shared with popups, which a sign-in or payment flow could not talk to without it.
fn register_bridge(user_content: &webkit6::UserContentManager) {
    if !user_content.register_script_message_handler(BRIDGE_EXECUTE_ROBLOX, Some(BRIDGE_WORLD)) {
        tracing::warn!(target: "webview", "could not register the {BRIDGE_EXECUTE_ROBLOX} bridge handler");
    }
    // Registered only under the probe switch: a handler nothing ever asks for
    // is harmless to leave registered, but there is no reason to hand a page
    // an extra name to enumerate when [`bridge_probe_enabled`] is off.
    if bridge_probe_enabled() && !user_content.register_script_message_handler(BRIDGE_PROBE, None) {
        tracing::warn!(target: "webview", "could not register the {BRIDGE_PROBE} diagnostic handler");
    }
    if press_probe_enabled() && !user_content.register_script_message_handler(PRESS_PROBE, None) {
        tracing::warn!(target: "webview", "could not register the {PRESS_PROBE} diagnostic handler");
    }
    // Independent of `bridge_probe_enabled()` -- see [`hybrid_launch_enabled`]'s
    // own doc for why the fix's own status reporting cannot depend on the
    // diagnostic probe being on.
    if hybrid_launch_enabled() && !user_content.register_script_message_handler(HYBRID_LAUNCH_LOG, Some(BRIDGE_WORLD)) {
        tracing::warn!(target: "webview", "could not register the {HYBRID_LAUNCH_LOG} handler");
    }

    // **`TopFrame` is load-bearing**, for the relay above all: see [`BRIDGE_WORLD`].
    user_content.add_script(&webkit6::UserScript::for_world(
        &bridge_relay(),
        webkit6::UserContentInjectedFrames::TopFrame,
        webkit6::UserScriptInjectionTime::Start,
        BRIDGE_WORLD,
        &[],
        &[],
    ));
    user_content.add_script(&webkit6::UserScript::new(
        &bridge_shim(),
        webkit6::UserContentInjectedFrames::TopFrame,
        webkit6::UserScriptInjectionTime::Start,
        &[],
        &[],
    ));
    // A separate script, always `AllFrames`: it only reports, and a frame it
    // cannot see is the one being measured.
    if press_probe_enabled() {
        user_content.add_script(&webkit6::UserScript::new(
            &press_probe_script(),
            webkit6::UserContentInjectedFrames::AllFrames,
            webkit6::UserScriptInjectionTime::Start,
            &[],
            &[],
        ));
    }
}

/// Wire `script-message-received` to [`forward_script_message`]. Separate from
/// [`register_bridge`] because it needs `view`, which can only be built after the
/// construct-only manager is finished.
fn wire_bridge_messages(user_content: &webkit6::UserContentManager, view: &webkit6::WebView) {
    // Weakly: the view owns this manager, so a strong reference back would mean
    // neither is ever freed.
    let bridge_view = view.downgrade();
    user_content.connect_script_message_received(Some(BRIDGE_EXECUTE_ROBLOX), move |_manager, value| {
        if let Some(view) = bridge_view.upgrade() {
            forward_script_message(&view, value);
        }
    });
    if bridge_probe_enabled() {
        user_content.connect_script_message_received(Some(BRIDGE_PROBE), move |_manager, value| {
            let text = value
                .is_string()
                .then(|| value.to_string_as_bytes())
                .flatten()
                .and_then(|bytes| std::str::from_utf8(bytes.as_ref()).ok().map(str::to_owned));
            match text {
                Some(text) => {
                    tracing::info!(target: "webview", "bridge probe (CORDIAL_WEBVIEW_BRIDGE_PROBE=1): {text}")
                }
                None => tracing::warn!(target: "webview", "bridge probe message arrived in an unexpected shape"),
            }
        });
    }
    // The press probe's own channel, printed the same way as the bridge
    // probe's: the switch is already the opt-in.
    if press_probe_enabled() {
        user_content.connect_script_message_received(Some(PRESS_PROBE), move |_manager, value| {
            let text = value
                .is_string()
                .then(|| value.to_string_as_bytes())
                .flatten()
                .and_then(|bytes| std::str::from_utf8(bytes.as_ref()).ok().map(str::to_owned));
            match text {
                Some(text) => tracing::info!(target: "webview", "press probe (CORDIAL_WEBVIEW_PRESS_PROBE=1): {text}"),
                None => tracing::warn!(target: "webview", "press probe message arrived in an unexpected shape"),
            }
        });
    }
    // The fix's own status channel -- install succeeded, or `Roblox.Hybrid.Game`
    // never appeared at all. Independent of `bridge_probe_enabled()`, same
    // reasoning as its registration above.
    if hybrid_launch_enabled() {
        user_content.connect_script_message_received(Some(HYBRID_LAUNCH_LOG), move |_manager, value| {
            let text = value
                .is_string()
                .then(|| value.to_string_as_bytes())
                .flatten()
                .and_then(|bytes| std::str::from_utf8(bytes.as_ref()).ok().map(str::to_owned));
            match text {
                Some(text) => tracing::debug!(target: "webview", "hybrid launch: {text}"),
                None => {
                    tracing::warn!(target: "webview", "hybrid launch status message arrived in an unexpected shape")
                }
            }
        });
    }
}

// ---------------------------------------------------- what a report needs, always
//
// Runs for every window `open` builds, prints no query string, cookie or
// page text, and touches nothing inside the page (#293). Challenge pages
// look for injected script, so presses are counted from GTK's side and the
// in-page probe ([`press_probe_enabled`]) stays opt-in.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_told_the_desktops_languages_and_no_others() {
        let told = |names: &[&str]| page_languages(names).join(",");
        // What glib answers for `LANG=en_CA.UTF-8`, then with `LANGUAGE=fr_CA:en_CA`.
        assert_eq!(told(&["en_CA.UTF-8", "en_CA", "en.UTF-8", "en", "C"]), "en-CA,en");
        assert_eq!(told(&["fr_CA", "fr", "en_CA", "en", "C"]), "fr-CA,fr,en-CA,en");
        assert_eq!(told(&["sr_RS@latin", "sr@latin", "sr_RS", "sr", "C"]), "sr-RS,sr");
        assert_eq!(told(&["en_CA", "en", "en_US", "en", "C"]), "en-CA,en,en-US");
        assert_eq!(told(&["fr_CA", "fr", "", "C"]), "fr-CA,fr", "`LANGUAGE=fr_CA:`");
        assert_eq!(told(&["C"]), "");
    }

    // Pins the conservative defaults: no chrome hidden, no domain forced, no
    // back button.
    #[test]
    fn a_default_request_hides_nothing_and_forces_nothing() {
        let r = WindowRequest::default();
        assert!(!r.hide_header);
        assert!(!r.show_domain_as_title);
        assert!(!r.back_button_visible);
        assert!(r.title.is_none());
        // The conservative default for a session, too: open signed out
        // rather than guess at a cookie nobody supplied.
        assert!(r.roblox_session_cookie.is_none());
        assert!(r.device_cookies.is_empty());
        // Same reasoning: no invented User-Agent, only one actually computed
        // and threaded through by the caller.
        assert!(r.user_agent.is_none());
    }

    /// A typo in either name leaves a page posting to nothing. That a message
    /// arrives, and from which frames, needs a display: `tests/webview_window.rs`.
    #[test]
    fn the_bridge_shim_installs_the_android_bridge_global() {
        let shim = bridge_shim();
        assert!(shim.contains("__globalRobloxAndroidBridge__"));
        assert!(shim.contains(BRIDGE_EXECUTE_ROBLOX));
        assert_eq!(BRIDGE_EXECUTE_ROBLOX, "executeRoblox");
    }
}
