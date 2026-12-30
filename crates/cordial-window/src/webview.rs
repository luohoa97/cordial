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

/// The DOM event that carries a message from the page's world to [`bridge_relay`].
/// Not a secret: only the page's own origin can dispatch on its document.
const BRIDGE_EVENT: &str = "cordial-bridge";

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
/// A callback because `cordial-runtime` depends on this crate; `bin/cordial-run/`'s
/// `install_webview_presenter` installs it.
type BridgeSink = dyn Fn(&str) + Send + Sync;
static BRIDGE_SINK: std::sync::OnceLock<std::sync::Arc<BridgeSink>> = std::sync::OnceLock::new();

thread_local! {
    /// The dialog [`open`] last presented, so a close the user did not make (the
    /// engine's `close-window`, or a join starting) can close it. Thread-local: GTK
    /// objects belong to the GTK main thread, where [`open`] and [`close_current`]
    /// run.
    static CURRENT_DIALOG: std::cell::RefCell<Option<adw::Dialog>> = const { std::cell::RefCell::new(None) };
}

/// Close the open web window as a user would, so `closed` still runs
/// `bin/cordial-run/`'s canvas raise and `report_window_closed`. GTK main thread only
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

/// Wraps `Roblox.Hybrid.Game.launchGame` once the page defines it. Empty when off.
fn hybrid_launch_prelude() -> String {
    if hybrid_launch_enabled() {
        format!(
            r#"
  const __cordialHybridLog = (text) => {{
    try {{ send("{log}", text); }} catch (_) {{ /* the fix must never be the reason the page breaks */ }}
  }};
  let __cordialHybridArmed = false;
  const __cordialTryIntercept = (hybrid) => {{
    try {{
      if (!hybrid || typeof hybrid !== "object") {{ return false; }}
      const game = hybrid.Game;
      if (!game || typeof game.launchGame !== "function") {{ return false; }}
      if (game.launchGame.__cordialIntercepted) {{ __cordialHybridArmed = true; return true; }}
      const original = game.launchGame;
      // Runs the page's own `launchGame` exactly as before -- its callback,
      // its analytics, its own promise resolution -- and additionally posts
      // the identical JSON payload through `executeRoblox`, the bridge this
      // file already owns end-to-end. This is Cordial implementing the layer
      // the page is already calling, not a patch to the page's own code: the
      // original function is never removed, only wrapped.
      const intercepted = function(payload, callback) {{
        try {{
          const bridge = window.__globalRobloxAndroidBridge__;
          // **Measured, not assumed:** round 6's own capture logged this
          // argument as a JSON-quoted string, which looked like proof it
          // always arrives pre-stringified -- but that capture went through
          // the diagnostic probe's own `__cordialDescribeArg`, which calls
          // `JSON.stringify` on anything that is not *already* a string, so
          // an object argument and a string argument were indistinguishable
          // in that log. A live call here, checked with a direct `typeof`,
          // arrived as a plain object, not a string. `executeRoblox` needs a
          // string (its own implementation calls `JSON.parse` on it), so
          // both shapes are handled rather than assuming either.
          let json = null;
          if (typeof payload === "string") {{
            json = payload;
          }} else if (payload && typeof payload === "object") {{
            try {{ json = JSON.stringify(payload); }} catch (_) {{ json = null; }}
          }}
          if (bridge && typeof bridge.executeRoblox === "function" && json !== null) {{
            bridge.executeRoblox(json);
          }} else {{
            __cordialHybridLog(
              "launchGame called but the bridge was not callable (bridge=" + typeof bridge +
              ", executeRoblox=" + (bridge && typeof bridge.executeRoblox) +
              ", payload=" + typeof payload + ")"
            );
          }}
        }} catch (e) {{
          // Logged, not swallowed silently -- AGENTS.md's rule against a stub
          // that lies applies here exactly: a call that looks like it
          // reached the bridge but actually threw must not read the same as
          // one that succeeded.
          __cordialHybridLog("launchGame's own bridge post threw: " + String(e && e.message));
        }}
        return original.apply(this, arguments);
      }};
      intercepted.__cordialIntercepted = true;
      game.launchGame = intercepted;
      __cordialHybridArmed = true;
      __cordialHybridLog("intercepted Roblox.Hybrid.Game.launchGame");
      return true;
    }} catch (e) {{
      __cordialHybridLog("could not intercept Roblox.Hybrid.Game.launchGame: " + String(e && e.message));
      return false;
    }}
  }};
  // `Hybrid` on the `Roblox` object gets the identical present-or-watch
  // treatment `Roblox` itself gets below, one level in: the website assigns
  // `Roblox` as one object literal with `Hybrid` already inside it in every
  // run measured so far, so the immediate check almost always succeeds --
  // but "almost always" is exactly the case this defends against, not the
  // common one.
  //
  // **Every backing store below is a closure-captured variable, never
  // `this.<something>`.** Measured directly on 2026-09-18: a first version
  // stored the watched value on `this` inside the getter (`this.
  // __cordialRobloxValue`), and `bundleVerifier.js` -- the same script round
  // 5 already found sensitive to exactly this kind of accessor -- calls the
  // installed getter with a receiver that is not `window`, or with none at
  // all, throwing `TypeError: undefined is not an object (evaluating
  // 'this.__cordialRobloxValue')` from inside the getter every time it did.
  // The diagnostic probe's own equivalent code never had this bug because it
  // takes a different shape on write (it replaces the accessor with a plain
  // data property immediately, so there is no getter left for anything to
  // call oddly); this needs the accessor to persist so a *later* read still
  // reports through it, so the fix is to stop depending on `this` at all.
  const __cordialArmHybrid = (roblox) => {{
    if (!roblox || typeof roblox !== "object") {{ return; }}
    if (__cordialTryIntercept(roblox.Hybrid)) {{ return; }}
    try {{
      const hdesc = Object.getOwnPropertyDescriptor(roblox, "Hybrid");
      if (!hdesc || hdesc.configurable) {{
        let hybridValue = hdesc ? hdesc.value : undefined;
        Object.defineProperty(roblox, "Hybrid", {{
          configurable: true,
          get() {{ return hybridValue; }},
          set(v) {{ hybridValue = v; __cordialTryIntercept(v); }},
        }});
      }}
    }} catch (e) {{
      __cordialHybridLog("could not watch Roblox.Hybrid for later assignment: " + String(e && e.message));
    }}
  }};
  try {{
    const rdesc = Object.getOwnPropertyDescriptor(window, "Roblox");
    if (rdesc && "value" in rdesc && rdesc.value) {{
      __cordialArmHybrid(rdesc.value);
    }} else if (!rdesc) {{
      let robloxValue;
      Object.defineProperty(window, "Roblox", {{
        configurable: true,
        get() {{ return robloxValue; }},
        set(v) {{ robloxValue = v; __cordialArmHybrid(v); }},
      }});
    }} else {{
      __cordialHybridLog("window.Roblox already has its own accessor; not watching it");
    }}
  }} catch (e) {{
    __cordialHybridLog("could not watch window.Roblox: " + String(e && e.message));
  }}
  setTimeout(() => {{
    if (!__cordialHybridArmed) {{
      __cordialHybridLog("Roblox.Hybrid.Game.launchGame never appeared within 5s; not installed");
    }}
  }}, 5000);
"#,
            log = HYBRID_LAUNCH_LOG,
        )
    } else {
        String::new()
    }
}

/// The probe adds a `post` helper and wraps `window.webkit.messageHandlers`, so it
/// must run before the plain lookup: one script, not two `UserScript`s, to make
/// that certain. See [`bridge_probe_enabled`].
fn probe_prelude() -> String {
    if bridge_probe_enabled() {
        format!(
            r#"
  const __cordialProbePost = (kind, detail) => {{
    try {{
      const h = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.{probe};
      if (h) h.postMessage(JSON.stringify({{kind, detail}}));
    }} catch (_) {{ /* the probe must never be the thing that breaks the page */ }}
  }};
  window.addEventListener("error", (e) => {{
    __cordialProbePost("window.onerror", {{
      message: String(e.message), filename: String(e.filename),
      lineno: e.lineno, colno: e.colno,
      stack: (e.error && e.error.stack) ? String(e.error.stack) : null,
    }});
  }});
  window.addEventListener("unhandledrejection", (e) => {{
    __cordialProbePost("unhandledrejection", {{
      reason: (e.reason && e.reason.stack) ? String(e.reason.stack) : String(e.reason),
    }});
  }});
  // `window.webkit.messageHandlers` is WebKit's own readonly IDL attribute,
  // not a plain data property -- reassigning it while "use strict" is active
  // (the whole shim runs strict, from the IIFE's own top line) throws a
  // TypeError, uncaught, right here, before a single line below this block
  // ever runs. Measured directly on 2026-09-18: with no try/catch, the very
  // first probe message on every popup was a same-origin-scrubbed
  // `{{"message":"Script error.","filename":"","lineno":0,"colno":0}}` --
  // the signature WebKit gives an exception thrown inside a UserScript's own
  // isolated world -- and the shim's remaining lines, including the bridge
  // install below, never executed at all. A follow-up Join click on that same
  // popup then produced `free(): corrupted unsorted chunks` in Cordial's own
  // log and the client stopped answering its devctl socket. Whether that
  // second failure is this throw or WebKitGTK's own handling of a Proxy over
  // a native host object is not established -- but an uncaught throw here is
  // reason enough on its own to guard it, since it was silently disabling the
  // bridge this switch exists to diagnose. `write` on the descriptor is
  // checked first so the common case (a build where this rejects) never
  // pays for a throw/catch at all.
  if (window.webkit && window.webkit.messageHandlers) {{
    const desc = Object.getOwnPropertyDescriptor(window.webkit, "messageHandlers");
    const replaceable = !desc || desc.writable || typeof desc.set === "function";
    if (replaceable) {{
      try {{
        window.webkit.messageHandlers = new Proxy(window.webkit.messageHandlers, {{
          get(target, prop, receiver) {{
            const value = Reflect.get(target, prop, receiver);
            if (prop !== "{probe}") {{
              __cordialProbePost("messageHandlers.get", {{ prop: String(prop), present: value !== undefined }});
            }}
            return value;
          }},
          has(target, prop) {{
            __cordialProbePost("messageHandlers.has", {{ prop: String(prop) }});
            return Reflect.has(target, prop);
          }},
        }});
      }} catch (e) {{
        __cordialProbePost("messageHandlers.wrap-failed", {{ message: String(e && e.message) }});
      }}
    }} else {{
      __cordialProbePost("messageHandlers.wrap-skipped", {{ reason: "not configurable/writable on this build" }});
    }}
  }}
  // Widened for issue #40 after `executeRoblox`/`RobloxWKHybrid` and
  // `__globalRobloxAndroidBridge__` all came back silent on a real Join
  // click: the analytics beacon Join fires
  // (`evt=playGameClicked`/`gamePlayIntent`, then
  // `privateServerJoin_Success`) proves the page believes it handed the join
  // off *successfully*, which rules out a dropped call and points at a
  // contract this file had never named at the time. That contract is now
  // known and implemented directly by [`hybrid_launch_enabled`]
  // (`Roblox.Hybrid.Game.launchGame`) -- found by watching `window.Roblox`
  // itself here, one level deep, until the page's own call to it was
  // visible. That `Roblox`/`Hybrid`/`Game`-specific wrapping is gone from
  // this probe now that the contract it found is shipped as the fix: keeping
  // two independent watchers on one page object, with the silent-conflict
  // wart the two used to have (see [`bridge_shim`]'s own doc), would be a
  // trap for the next person to read this file rather than a diagnostic
  // worth keeping. What is still here is the generic candidate-name sweep
  // below, which answers a different, still-open question -- whether the
  // page ever reaches for some *other* native-sounding global this file has
  // not yet named.
  //
  // Every name below is watched two ways: a name currently absent gets a
  // logging accessor installed in its place (a read is reported instead of
  // silently coming back `undefined`, which is the whole point -- a page
  // probing for a name Cordial never registered would otherwise look
  // identical to one not probing at all); a name already present gets
  // wrapped in a `Proxy` the same guarded way `messageHandlers` is above,
  // so reads of *its* properties are visible too.
  {{
    const CANDIDATES = [
      "RobloxWKHybrid", "AndroidBridge", "JSBridge", "ReactNativeWebView",
      "AndroidInterface", "NativeInterface", "WebViewJavascriptBridge",
      "Bridge", "external",
    ];
    // **The getter below must carry a setter, and this is not optional.**
    // Measured directly on 2026-09-18: a first version installed a bare
    // `get()` with no `set()` on every currently-absent name, including
    // `window.Roblox` below. `window.Roblox` is not a native candidate at
    // all -- it is the page's *own* namespace object, initialised by its own
    // bootstrap with something in the shape of `Roblox = Roblox || {{}}`. A
    // getter with no setter makes that assignment a silent no-op in
    // non-strict code (the property has no `[[Set]]`, so nothing is stored,
    // and the getter goes on returning `undefined` forever after). Every
    // later reference the page's own bootstrap makes to `Roblox.<anything>`
    // then throws `TypeError: undefined is not an object`, and the page dies
    // rendering a blank popup -- which round 4 first read as "the site
    // serves a broken bundle under an Android UA" before noticing the same
    // crash also now hit the default Windows identity, which round 3 had
    // exercised repeatedly with no such failure. The break was never the
    // page or the UA; it was this probe's own missing setter, installed one
    // round earlier. Every name below gets a real setter now: it replaces
    // the accessor with a plain, writable, configurable data property
    // holding whatever the page assigned, so a legitimate write behaves
    // exactly as it would with no probe installed at all, and is logged
    // rather than silently allowed to look identical to one that was not.
    for (const name of CANDIDATES) {{
      try {{
        const desc = Object.getOwnPropertyDescriptor(window, name);
        if (!desc) {{
          Object.defineProperty(window, name, {{
            configurable: true,
            get() {{
              __cordialProbePost("global.read", {{ name, present: false }});
              return undefined;
            }},
            set(v) {{
              __cordialProbePost("global.write", {{ name, type: typeof v }});
              Object.defineProperty(window, name, {{
                value: v, writable: true, configurable: true, enumerable: true,
              }});
            }},
          }});
        }} else {{
          __cordialProbePost("global.present", {{ name, type: typeof desc.value }});
        }}
      }} catch (e) {{
        __cordialProbePost("global.probe-failed", {{ name, message: String(e && e.message) }});
      }}
    }}
    // Free, per the switch's own doc: settles whether a user-agent gate
    // could be why Join never reaches for any of the above, without needing
    // to catch a read of it in the act.
    __cordialProbePost("navigator.userAgent", {{ value: String(navigator.userAgent) }});
  }}
"#,
            probe = BRIDGE_PROBE,
        )
    } else {
        String::new()
    }
}

/// The `bridge` constant: the object the page calls, wrapped in a `Proxy` under the probe.
fn bridge_object() -> String {
    if bridge_probe_enabled() {
        format!(
            r#"const bridgeImpl = {{}};
  Object.defineProperty(bridgeImpl, "{a}", {{
    value: (query) => send("{a}", query),
    enumerable: true, writable: false, configurable: false
  }});
  const bridge = new Proxy(bridgeImpl, {{
    get(target, prop, receiver) {{
      const value = Reflect.get(target, prop, receiver);
      __cordialProbePost("globalRobloxAndroidBridge.get", {{ prop: String(prop), present: value !== undefined }});
      return value;
    }},
    has(target, prop) {{
      __cordialProbePost("globalRobloxAndroidBridge.has", {{ prop: String(prop) }});
      return Reflect.has(target, prop);
    }},
  }});"#,
            a = BRIDGE_EXECUTE_ROBLOX,
        )
    } else {
        format!(
            r#"const bridge = {{}};
  Object.defineProperty(bridge, "{a}", {{
    value: (query) => send("{a}", query),
    enumerable: true, writable: false, configurable: false
  }});"#,
            a = BRIDGE_EXECUTE_ROBLOX,
        )
    }
}

/// The script every view needs, popups included. The page calls
///
/// ```text
/// window.__globalRobloxAndroidBridge__.executeRoblox(jsonString)
/// ```
///
/// and without that global concludes it is not in an app. Adapted from mocktail
/// (`src/webview/webview_helper_policy.cc`, Apache-2.0), except that the page has
/// no message handler of its own: `send` hands the string to [`bridge_relay`].
///
/// Not writable or configurable, so a page cannot replace it. Policy is still
/// checked on every message, as this runs in the page's world. **Never log the
/// payload.** `send` throws when nothing took the message, so that a page is never
/// told a lost command was delivered.
fn bridge_shim() -> String {
    let hybrid_launch_prelude = hybrid_launch_prelude();
    let probe_prelude = probe_prelude();
    let bridge_object = bridge_object();
    format!(
        r#"(() => {{
  "use strict";
  const send = (handler, text) => {{
    const message = new CustomEvent("{BRIDGE_EVENT}", {{ cancelable: true, detail: JSON.stringify([handler, text]) }});
    if (document.dispatchEvent(message)) {{ throw new Error("the app did not take the message"); }}
  }};
{hybrid_launch_prelude}
{probe_prelude}
  {bridge_object}
  try {{
    Object.defineProperty(window, "__globalRobloxAndroidBridge__", {{
      value: bridge, enumerable: true, writable: false, configurable: false
    }});
  }} catch (_) {{ /* a page may not replace the native bridge */ }}
}})();"#
    )
}

/// The other half of [`bridge_shim`], in [`BRIDGE_WORLD`]: posts what the page
/// hands over to the handler it names.
fn bridge_relay() -> String {
    format!(
        r#"document.addEventListener("{BRIDGE_EVENT}", (message) => {{
  const [handler, text] = JSON.parse(message.detail);
  const command = handler === "{BRIDGE_EXECUTE_ROBLOX}" ? JSON.parse(text) : text;
  window.webkit.messageHandlers[handler].postMessage(command);
  message.preventDefault();
}});"#
    )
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

/// [`press_probe_enabled`]'s script, injected into **every frame** since the
/// challenge is likely a cross-origin iframe. It reports through [`PRESS_PROBE`],
/// registered only while the switch is on, and times holds within the frame.
fn press_probe_script() -> String {
    r#"(() => {
  const h = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.cordialPressProbe;
  if (!h) { return; }
  let isTop = false;
  try { isTop = window.self === window.top; } catch (_) {}
  const here = { href: location.href, isTop: isTop };
  const caps = Object.assign({}, here, {
    pointerEvent: typeof window.PointerEvent !== "undefined",
    maxTouchPoints: navigator.maxTouchPoints,
    hasTouchStart: "ontouchstart" in window,
    pointerFine: matchMedia("(pointer: fine)").matches,
    pointerCoarse: matchMedia("(pointer: coarse)").matches,
    hoverHover: matchMedia("(hover: hover)").matches,
    webdriver: navigator.webdriver === true,
    userAgent: navigator.userAgent
  });
  h.postMessage("press-probe capabilities " + JSON.stringify(caps));
  if (window.__cordialPressProbeInstalled) { return; }
  window.__cordialPressProbeInstalled = true;
  const counts = { pointerdown: 0, pointerup: 0, mousedown: 0, mouseup: 0, touchstart: 0, touchend: 0 };
  let last = null;
  let downAt = null;
  let lastHoldMs = null;
  let maxHoldMs = 0;
  const record = (e) => {
    last = { type: e.type, pointerType: e.pointerType || null, button: e.button,
             target: e.target && e.target.tagName ? e.target.tagName : null,
             x: Math.round(e.clientX || 0), y: Math.round(e.clientY || 0) };
  };
  for (const type of Object.keys(counts)) {
    document.addEventListener(type, (e) => {
      counts[type]++;
      record(e);
      if (type === "pointerdown" || type === "mousedown" || type === "touchstart") {
        downAt = performance.now();
      } else if ((type === "pointerup" || type === "mouseup" || type === "touchend") && downAt !== null) {
        lastHoldMs = Math.round(performance.now() - downAt);
        maxHoldMs = Math.max(maxHoldMs, lastHoldMs);
        downAt = null;
      }
    }, true);
  }
  setInterval(() => {
    h.postMessage("press-probe counts " + JSON.stringify({
      frame: here, counts: counts, last: last, lastHoldMs: lastHoldMs, maxHoldMs: maxHoldMs,
      heldNow: downAt !== null
    }));
  }, 1000);
})()"#
        .to_string()
}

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

/// One web window's account of itself, printed as one line when it closes.
#[derive(Default)]
struct WindowReport {
    opened: Option<std::time::Instant>,
    signed_in: bool,
    presses: u32,
    releases: u32,
    holds: u32,
    longest_hold: std::time::Duration,
    /// The latest press. Kept after its release, for the requests that follow it.
    hold: Option<Hold>,
    bridge: Counts,
    hosts: Counts,
    refusals: Refusals,
    blocked: u32,
    unresponsive: u32,
    ended: Option<String>,
}

impl WindowReport {
    fn press(&mut self) {
        self.end_press("another press began before its release");
        self.log_hold();
        self.presses += 1;
        self.hold = Some(Hold {
            number: self.presses,
            at: self.opened.map(|t| t.elapsed()).unwrap_or_default(),
            since: std::time::Instant::now(),
            length: Default::default(),
            ended: None,
            lost_focus: false,
            left_view: false,
            answers: Counts::new(),
        });
    }

    fn end_press(&mut self, how: &'static str) {
        if let Some(hold) = self.hold.as_mut().filter(|h| h.ended.is_none()) {
            hold.ended = Some(how);
            hold.length = hold.since.elapsed();
            self.longest_hold = self.longest_hold.max(hold.length);
        }
    }

    fn release(&mut self) {
        self.releases += 1;
        self.end_press("released");
    }

    /// Print the latest press, once the next one or the window's end says no
    /// more answers belong to it. The first twelve; the summary counts them all.
    fn log_hold(&mut self) {
        let Some(hold) = self.hold.take().filter(Hold::worth_a_line) else { return };
        self.holds += 1;
        if self.holds <= 12 {
            tracing::info!(target: "webview", "{}", hold.describe());
        }
    }
}

/// How many web windows of this process held a security check. One log had three
/// in two minutes, which nothing in it said.
static CHECKS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Set when a window closes on a sign-in check that refused a real hold.
static SIGN_IN_REFUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the web window that just closed held a sign-in check that never let
/// a person through although they held its button. Says so once. For a `closed`
/// handler connected after [`open`] returned, which runs after its own.
pub fn take_sign_in_refused() -> bool {
    SIGN_IN_REFUSED.swap(false, std::sync::atomic::Ordering::Relaxed)
}

thread_local! {
    // ponytail: one report per process, which is one window at a time in
    // practice (`CURRENT_DIALOG`); a second `open` before the first closes
    // restarts it. Key it by dialog if two ever coexist.
    static REPORT: std::cell::RefCell<Option<WindowReport>> = const { std::cell::RefCell::new(None) };
}

fn report(f: impl FnOnce(&mut WindowReport)) {
    REPORT.with(|r| {
        if let Some(r) = r.borrow_mut().as_mut() {
            f(r);
        }
    });
}

/// The vendor of the GPU the firmware put the display on. Web windows draw on
/// the desktop's GPU, not on the device the game picks, so the game's own
/// `vulkan: physical device` line does not answer this.
fn display_gpu() -> String {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else { return "unknown".into() };
    for entry in entries.flatten() {
        let dev = entry.path().join("device");
        let read = |f: &str| std::fs::read_to_string(dev.join(f)).unwrap_or_default().trim().to_lowercase();
        if read("boot_vga") != "1" {
            continue;
        }
        let vendor = read("vendor");
        return match vendor.as_str() {
            "0x10de" => "NVIDIA".into(),
            "0x1002" => "AMD".into(),
            "0x8086" => "Intel".into(),
            _ => vendor,
        };
    }
    "unknown".into()
}

/// The variables that change how WebKit and GTK draw. Every one of them was
/// asked about in #293, and two of them were the answer.
fn drawing_overrides() -> String {
    let set: Vec<String> = ["WEBKIT_DISABLE_COMPOSITING_MODE", "WEBKIT_DISABLE_DMABUF_RENDERER", "GSK_RENDERER"]
        .iter()
        .filter_map(|name| std::env::var(name).ok().map(|v| format!("{name}={v}")))
        .collect();
    if set.is_empty() {
        "no drawing overrides".into()
    } else {
        set.join(" ")
    }
}

fn host_of(uri: &str) -> String {
    glib::Uri::parse(uri, glib::UriFlags::NONE).ok().and_then(|u| u.host().map(|h| h.to_string())).unwrap_or_default()
}

/// Start [`WindowReport`] for `view`, and wire the observers that fill it.
fn install_window_report(view: &webkit6::WebView, signed_in: bool) {
    REPORT.with(|r| {
        *r.borrow_mut() =
            Some(WindowReport { opened: Some(std::time::Instant::now()), signed_in, ..Default::default() })
    });

    // At realize, because the GTK renderer is chosen with the window.
    view.connect_realize(|v| {
        let renderer = v
            .native()
            .and_then(|n| n.renderer())
            .map(|r| r.type_().name().to_string())
            .unwrap_or_else(|| "unknown".into());
        tracing::info!(
            target: "webview",
            "environment: WebKitGTK {}.{}.{}, display GPU {}, GTK renderer {renderer}, {}",
            webkit6::functions::major_version(),
            webkit6::functions::minor_version(),
            webkit6::functions::micro_version(),
            display_gpu(),
            drawing_overrides(),
        );
        log_session(v);
    });

    // Capture phase and always `Proceed`: it sees each press before WebKit and
    // keeps none, telling "never reached the window" from "WebKit had it"
    // (#293).
    let presses = gtk4::EventControllerLegacy::new();
    presses.set_propagation_phase(gtk4::PropagationPhase::Capture);
    presses.connect_event(|_, event| {
        use gtk4::gdk::EventType;
        match event.event_type() {
            EventType::ButtonPress | EventType::TouchBegin => report(WindowReport::press),
            EventType::ButtonRelease | EventType::TouchEnd => report(WindowReport::release),
            EventType::TouchCancel => report(|r| r.end_press("cancelled by the desktop")),
            _ => {}
        }
        glib::Propagation::Proceed
    });
    view.add_controller(presses);

    // While a button is down GTK keeps sending the view its motion, with
    // coordinates outside it once the pointer has left.
    let motion = gtk4::EventControllerMotion::new();
    motion.set_propagation_phase(gtk4::PropagationPhase::Capture);
    motion.connect_motion(|motion, x, y| {
        if motion.widget().is_some_and(|w| !w.contains(x, y)) {
            during_press(|hold| hold.left_view = true);
        }
    });
    view.add_controller(motion);
    // GTK marks every widget of a window that is not the active one.
    view.connect_state_flags_changed(|v, _| {
        if v.state_flags().contains(gtk4::StateFlags::BACKDROP) {
            during_press(|hold| hold.lost_focus = true);
        }
    });

    view.connect_web_process_terminated(|_, reason| {
        tracing::warn!(target: "webview", "the web process ended: {reason:?}");
        report(|r| r.ended = Some(format!("{reason:?}")));
    });
    view.connect_is_web_process_responsive_notify(|v| {
        if v.is_web_process_responsive() {
            tracing::info!(target: "webview", "the web process is responding again");
        } else {
            tracing::warn!(target: "webview", "the web process stopped responding");
            report(|r| r.unresponsive += 1);
        }
    });

    // Host and masked path, never the query, which can hold a one-time ticket.
    // An answer outside 2xx/3xx is printed as it happens.
    view.connect_resource_load_started(|_, resource, request| {
        let uri = request.uri().map(|u| u.to_string()).unwrap_or_default();
        let host = host_of(&uri);
        if host.is_empty() {
            return;
        }
        let place = format!("{host}{}", webview_policy::loggable_path(&uri));
        // What makes a later request the same one: the method and the address
        // without its query. Kept to compare, never printed.
        let same = format!(
            "{} {}",
            request.http_method().unwrap_or_default(),
            uri.split(['?', '#']).next().unwrap_or_default()
        );
        // The press this request followed, so that a slow answer is not put
        // down to the next one.
        let mut press = None;
        report(|r| press = r.hold.as_ref().map(|h| h.number));
        let answered = move |rep: &mut WindowReport, host: &str, status: &str| {
            bump(&mut rep.hosts, host.to_string());
            if let Some(hold) = rep.hold.as_mut().filter(|h| Some(h.number) == press) {
                bump(&mut hold.answers, format!("{host} {status}"));
            }
        };
        resource.connect_finished({
            let (place, host, same) = (place.clone(), host.clone(), same.clone());
            move |r| {
                // 0 is a load that failed, and `failed` has already said so.
                let status = r.response().map(|resp| resp.status_code()).unwrap_or(0);
                if status == 0 {
                    return;
                }
                report(|rep| answered(rep, &host, &status.to_string()));
                if (200..400).contains(&status) {
                    report(|rep| rep.refusals.accepted(&same));
                } else {
                    tracing::info!(target: "webview", "request answered {status}: {place}");
                    report(|rep| rep.refusals.refused(&same, &host, format!("{status} {place}")));
                }
            }
        });
        resource.connect_failed(move |_, err| {
            // A page abandoning its own request is not a failure worth a line.
            if err.matches(webkit6::NetworkError::Cancelled) {
                return;
            }
            tracing::info!(target: "webview", "request failed: {place}: {err}");
            report(|rep| {
                answered(rep, &host, "failed");
                rep.refusals.refused(&same, &host, format!("failed {place}"));
            });
        });
    });
}

fn during_press(f: impl FnOnce(&mut Hold)) {
    report(|r| {
        if let Some(hold) = r.hold.as_mut().filter(|h| h.ended.is_none()) {
            f(hold);
        }
    });
}

/// The session settings a security check can react to, read back from WebKit
/// rather than repeated from [`open`]. Never a cookie, only the rules for them.
fn log_session(view: &webkit6::WebView) {
    let Some(session) = view.network_session() else { return };
    let on = |yes: bool| if yes { "on" } else { "off" };
    let native = webkit6::prelude::WebViewExt::settings(view)
        .and_then(|s| s.user_agent())
        .is_some_and(|ua| ua.contains("ROBLOX Android App") && ua.contains("Hybrid()"));
    let rest = format!(
        "tracking prevention {}, stored on disk {}, native-bridge User-Agent {}",
        on(session.is_itp_enabled()),
        if session.is_ephemeral() { "no" } else { "yes" },
        on(native),
    );
    let Some(cookies) = session.cookie_manager() else { return };
    let held = web_session::hold(&session);
    cookies.accept_policy(gtk4::gio::Cancellable::NONE, move |policy| {
        let _held = held;
        let policy = policy.map(|p| format!("{p:?}")).unwrap_or_else(|e| format!("unknown ({e})"));
        tracing::info!(target: "webview", "session: cookies accepted {policy}, {rest}");
    });
}

/// Print [`WindowReport`] as one line and end it. The line a maintainer
/// reads first: how long, whether presses arrived, what the page told the
/// app, what the server refused.
fn finish_window_report() {
    let Some(mut r) = REPORT.with(|r| r.borrow_mut().take()) else { return };
    r.end_press("still down when the window closed");
    r.log_hold();
    let open_s = r.opened.map(|t| t.elapsed().as_secs()).unwrap_or(0);
    let process = match (&r.ended, r.unresponsive) {
        (Some(reason), _) => format!("ended ({reason})"),
        (None, 0) => "responsive throughout".into(),
        (None, n) => format!("stopped responding {n} time(s)"),
    };
    let check = check_outcome(&r.bridge);
    // Signed in already, a check guards something else and there is no sign-in
    // to find another way round.
    if !r.signed_in && check.is_some_and(|c| c.refused_a_hold(r.longest_hold)) {
        SIGN_IN_REFUSED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let check = check.map(|outcome| {
        let outcome = outcome.describe(r.presses);
        let nth = CHECKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let mut providers = Counts::new();
        r.hosts.iter().filter_map(|(host, _)| check_provider(host)).for_each(|p| bump(&mut providers, p.into()));
        let providers: Vec<_> = providers.into_iter().map(|(name, _)| name).collect();
        let providers = if providers.is_empty() { "provider not seen".into() } else { providers.join(", ") };
        format!("security check {nth} since Roblox started ({providers}): {outcome}; ")
    });
    let nothing = |_: &str| false;
    tracing::info!(
        target: "webview",
        "window summary: open {open_s} s; {}presses reaching the view {} (released {}, \
         held or interrupted {}, longest hold {:.1} s); bridge: {}; refused: {}; \
         refused, then accepted on a retry: {}; blocked navigations {}; web process {}; hosts: {}",
        check.unwrap_or_default(),
        r.presses,
        r.releases,
        r.holds,
        r.longest_hold.as_secs_f32(),
        counted(&r.bridge, 12, nothing),
        counted(&r.refusals.list(false), 8, nothing),
        counted(&r.refusals.list(true), 8, nothing),
        r.blocked,
        process,
        counted(&r.hosts, 10, |host| check_provider(host).is_some() || r.refusals.host_failed(host)),
    );
}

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
fn install_navigation_policy(view: &webkit6::WebView) {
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

fn install_nav_probe(view: &webkit6::WebView) {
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
/// `chrome_parent` is what [`open`] presents against.
fn install_popup_handling(view: &webkit6::WebView, chrome_parent: gtk4::Widget, user_agent: Option<String>) {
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
    chrome_parent: gtk4::Widget,
    user_agent: Option<String>,
) -> webkit6::WebView {
    let user_content = webkit6::UserContentManager::new();
    register_bridge(&user_content);

    // No `settings` construct property, unlike [`open`]: mocktail applies them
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
    view.connect_ready_to_show(move |v| {
        let Some(dialog) = unpresented.borrow_mut().take() else { return };
        let host = webview_policy::evaluate(&v.uri().map(|u| u.to_string()).unwrap_or_default()).host;
        header.set_title_widget(Some(&adw::WindowTitle::new(&host, "")));
        dialog.set_title(&host);
        present_with_size(&dialog, &chrome_parent);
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
