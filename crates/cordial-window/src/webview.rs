//! The in-experience web window, as a dialog attached to the client.
//!
//! Roblox keeps a browser inside itself (account settings, buying Robux, sign-in
//! and more). Without it those buttons do nothing at all.
//!
//! Informed by mocktail's implementation, Copyright 2026 komaruworld,
//! Apache-2.0 — see `NOTICE` and `third_party/mocktail-webview/`. The security
//! rules are theirs and live in [`crate::webview_policy`]; this file is Cordial's
//! own window and does not share their structure. Apache-2.0 section 4(b): a
//! derived work, saying so.
//!
//! ## Why a dialog
//!
//! The engine exports `getHideHeaderKey`, `getShowDomainAsTitleKey` and
//! `getBackButtonVisibleKey`, which is chrome for an in-app overlay, not a
//! browser window. An `AdwDialog` is attached to the client window.
//!
//! It draws inside the parent's surface, which the engine's canvas is a
//! subsurface *above* (ADR-011), so the canvas has to be lowered while a dialog
//! from [`open`] is up or the dialog is invisible. That is
//! `WaylandWindow::webview_dialog_opened`/`webview_dialog_closed` in
//! `cordial-runtime`'s `android/wayland/placement.rs`.
//!
//! ## Why in-process
//!
//! mocktail's web view is a separate process because its engine process has no
//! GTK. Cordial's already has (ADR-011), so the view is a widget, a separate
//! process could not present an attached dialog, and page isolation comes from
//! WebKit's own web and network processes and sandbox.
//! `docs/analysis/webview-surface.md` section 5 is the fuller version. It would
//! be reconsidered if WebKit crashes were measured taking Cordial down.
//!
//! ## Security
//!
//! **Every bridge message is origin-checked.** This window is where a user signs
//! in and pays. Every navigation goes through
//! [`crate::webview_policy::evaluate`], and every bridge message is checked
//! again against the page's *current* address (see [`open`]), since a page can
//! navigate itself away after loading privileged, as mocktail's
//! `IsPrivilegedBridgeAllowed` does.
//!
//! **A popup is not exempt**: [`install_popup_handling`] gives `window.open()`
//! windows the same registration, policy and origin check.

use adw::prelude::*;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::glib;
use webkit6::prelude::*;

use crate::{webview_captcha, webview_policy};

/// The two message-handler names mocktail's bridge registers, kept identical
/// here so a page written against either app's bridge finds the same handler
/// name present (whether it gets an answer is the origin check, not this).
/// Named in `third_party/mocktail-webview/webview_helper_policy.h`, itself
/// citing `kExecuteRobloxHandler`/`kRobloxWkHybridHandler`.
const BRIDGE_EXECUTE_ROBLOX: &str = "executeRoblox";
const BRIDGE_ROBLOX_WK_HYBRID: &str = "RobloxWKHybrid";

/// A third handler name, ours alone -- never claimed to be part of Roblox's
/// own contract. Registered and wired only when [`bridge_probe_enabled`], so
/// [`bridge_shim`]'s probe instrumentation has somewhere to report what the
/// page actually touches.
const BRIDGE_PROBE: &str = "cordialBridgeProbe";

/// `CORDIAL_WEBVIEW_BRIDGE_PROBE=1`: instrument the page's own JS to see what it
/// reaches for. Reports through [`BRIDGE_PROBE`] (console-to-stdout printed
/// nothing on this build):
///
/// 1. `window.onerror`/`unhandledrejection`, so a thrown handler is visible.
/// 2. A `Proxy` on `window.webkit.messageHandlers` naming every property the page
///    asks for, including ones that come back `undefined`.
/// 3. The same on `window.__globalRobloxAndroidBridge__`.
///
/// Off by default: it reports the page's own property accesses.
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

/// Intercept `Roblox.Hybrid.Game.launchGame(payload, callback)`, on unless
/// [`HYBRID_LAUNCH_DISABLE_VAR`] is set (issues #40 and #34: the Servers list's
/// Join did nothing).
///
/// `Roblox.Hybrid` is the *page's own* object, so nothing native received the
/// call. [`bridge_shim`] wraps `launchGame` once the page defines it: the
/// original still runs, and the payload is also posted through `executeRoblox`,
/// where `cordial_runtime::webview::forward_bridge_message` hands it to
/// `deeplink::publish_hybrid_game_launch` rather than to
/// `signalJavascriptCallback`, whose JSON-RPC shape it does not match. If
/// `Roblox.Hybrid.Game` never appears nothing is wrapped and
/// [`HYBRID_LAUNCH_LOG`] says so.
///
/// Measured joining the exact `instanceId` on public games; private servers are
/// untested. `docs/analysis/app-bridge.md` section 9.
fn hybrid_launch_enabled() -> bool {
    std::env::var_os(HYBRID_LAUNCH_DISABLE_VAR).is_none()
}

/// Where a bridge message goes once it has passed
/// [`webview_policy::bridge_message_acceptable`] against the page's *current*
/// address.
///
/// A callback because `cordial-runtime` depends on this crate, not the reverse.
/// `bin/load/`'s `install_webview_presenter` installs a sink that forwards to
/// `cordial_runtime::webview::forward_bridge_message`.
type BridgeSink = dyn Fn(&str) + Send + Sync;
static BRIDGE_SINK: std::sync::OnceLock<std::sync::Arc<BridgeSink>> = std::sync::OnceLock::new();

thread_local! {
    /// The dialog most recently presented by [`open`], so a close that did not
    /// originate from the user's own click on it -- the engine asking on
    /// `close-window`, or `cordial_runtime::webview` deciding a join has actually
    /// started -- has something to call `.close()` on. `None` once that dialog's
    /// own `closed` signal has fired, by whichever path.
    ///
    /// Thread-local because GTK objects are `Rc`-refcounted, not atomically, and
    /// so belong to the GTK main thread. [`open`] and [`close_current`] both run
    /// there; a call from any other thread would find nothing open.
    static CURRENT_DIALOG: std::cell::RefCell<Option<adw::Dialog>> = const { std::cell::RefCell::new(None) };
}

/// Close the currently-open web window, the same way a user dismissing it
/// would, so everything already wired to `AdwDialog`'s own `closed` signal --
/// `bin/load/`'s canvas-raise and its `report_window_closed` call to the engine
/// -- still runs. Callers do not need a second, parallel "tell the engine it
/// closed" step; that is the entire point of going through the same signal
/// rather than reaching for a lower-level teardown.
///
/// Must be called from the GTK main thread, same as [`open`] itself --
/// callers re-enter it via `glib::MainContext::default().invoke` first.
///
/// Returns `false`, and says why, both when there was nothing open to close
/// and when `AdwDialog::close` itself declined the request -- either is worth
/// seeing rather than folding into a single silent no-op, the discipline this
/// whole module holds itself to for every other refusal.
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

#[derive(Clone, Copy)]
enum BridgeHandler {
    ExecuteRoblox,
    RobloxWkHybrid,
}

impl BridgeHandler {
    /// The registered handler name this variant answers for, so a rejection
    /// log can say which of the two contracts a malformed message arrived
    /// on without printing the message itself.
    fn name(self) -> &'static str {
        match self {
            BridgeHandler::ExecuteRoblox => BRIDGE_EXECUTE_ROBLOX,
            BridgeHandler::RobloxWkHybrid => BRIDGE_ROBLOX_WK_HYBRID,
        }
    }
}

/// A one-word JS type name for `value`, for the rejection log below -- never
/// the value itself, which may be whatever the page and the engine are
/// mid-conversation about. `object` covers the case a page posted an object
/// with no `command` string property, which reads identically to an
/// `is_object()` failure in the log unless something distinguishes them; this
/// does not distinguish that further because doing so would mean walking the
/// object's own properties, and this function's whole job is to say what
/// arrived without looking at what it says.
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

fn forward_script_message(view: &webkit6::WebView, value: &webkit6::javascriptcore::Value, handler: BridgeHandler) {
    // Match mocktail's two distinct handler contracts. executeRoblox posts an
    // object whose complete JSON representation is the command; RobloxWKHybrid
    // posts an envelope and the native receives only its string `command`.
    // Treating both signals as the former was subtle: both handlers existed,
    // the callback ran, and the engine still received the wrong bytes for Join.
    let command = match handler {
        BridgeHandler::ExecuteRoblox if value.is_object() => value.to_json(0).map(|s| s.to_string()),
        BridgeHandler::RobloxWkHybrid if value.is_object() => value
            .object_get_property("command")
            .filter(|property| property.is_string())
            .and_then(|property| property.to_string_as_bytes())
            .and_then(|bytes| std::str::from_utf8(bytes.as_ref()).ok().map(str::to_owned)),
        _ => None,
    };
    // Named by handler and shaped by JS type, rather than a bare "malformed":
    // this is the one place that distinguishes "a message arrived on this
    // handler but was not the shape expected" from the silence a page
    // opening a *second* window produces instead (see
    // `install_popup_handling`'s doc) -- two failure modes that otherwise
    // both read as "pressing the button did nothing". The type name is
    // logged, never the value -- a JS type says nothing about what the page
    // and the engine were mid-conversation about.
    let Some(command) = command.filter(|command| !command.is_empty()) else {
        tracing::warn!(
            target: "webview",
            "rejected a malformed {} bridge command (arrived as {})",
            handler.name(),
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
    // Named, not quoted: the module and function the page called, and the
    // feature for a sign-in check, so a report says what the page asked of the
    // app even without `bridge` tracing. A sign-in that stalls after the
    // window opened was indistinguishable from one where the page never spoke
    // (#83), and the difference is the whole diagnosis.
    let described = webview_policy::describe_command(&command).unwrap_or_else(|| "(not a hybrid command)".into());
    tracing::debug!(target: "webview", "bridge command {described} ({} bytes, via {})", command.len(), handler.name());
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

/// Answer a security-check page's `CaptchaShown`/`CaptchaSuccess` command, and
/// close the window once the user has passed.
///
/// Forwarding to the engine is not enough on its own: the page waits for its
/// `callbackID` to be answered in the page itself, and a window that never
/// answers is left on "Verification complete" for ever (#83). See
/// [`webview_captcha`] for the command shape and where it comes from. Any
/// other command is left alone.
///
/// **The page answering `true` is what closes the window**, not merely a
/// `CaptchaSuccess` having arrived, so a page with no bridge to answer is not
/// closed on a guess.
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

/// Install the sink [`open`]'s bridge handler forwards an approved message
/// to. Only the first call takes effect — see `cordial_runtime::webview::
/// set_presenter`'s doc for why two installations racing is a bug worth
/// seeing rather than one that resolves itself silently.
pub fn set_bridge_sink(f: impl Fn(&str) + Send + Sync + 'static) {
    if BRIDGE_SINK.set(std::sync::Arc::new(f)).is_err() {
        tracing::warn!(target: "webview", "set_bridge_sink called twice; keeping the first sink installed");
    }
}

/// How the engine asked for the window to look.
///
/// Field names deliberately match the protocol's own keys — `hideHeader`,
/// `showDomainAsTitle` — because the engine's `getHideHeaderKey()` and friends
/// are what fill them, and a rename here would make the correspondence something
/// a reader has to work out.
#[derive(Debug, Clone, Default)]
pub struct WindowRequest {
    pub url: String,
    pub title: Option<String>,
    pub hide_header: bool,
    pub show_domain_as_title: bool,
    pub back_button_visible: bool,
    /// A validated `.ROBLOSECURITY` value to seed this window's cookie jar
    /// with before the first load, or `None` to open signed out.
    ///
    /// Deliberately not something this module fetches for itself. The runtime
    /// owns the live cookie jar; the shared secret backend only knows its saved
    /// form. `cordial_runtime::webview::extract_roblosecurity` does
    /// the validation (RFC 6265 `cookie-octet`, a length bound) that has to
    /// happen before a value reaches a `Set-Cookie` header; this field only
    /// carries the already-checked result.
    pub roblox_session_cookie: Option<String>,
    /// `dark`, `light` or `system`, for the site's own `RBXThemeOverride`
    /// cookie. The site otherwise keeps its theme in local storage, which this
    /// window starts without, so every page opened light whatever Roblox used.
    pub theme: Option<&'static str>,
    /// The `User-Agent` this window should send, or `None` for WebKitGTK's default.
    ///
    /// With the default, roblox.com serves the desktop site with its own navigation
    /// bar above the page the engine asked for. The string is the one
    /// `cordial_runtime::webview::user_agent` hands out from
    /// `native/init_params.cpp`, not a second copy.
    pub user_agent: Option<String>,
}

/// Open a web window for `request`, attached to `parent`.
///
/// Returns the dialog so a later `closeWindow` or `mutateWindow` can find it
/// again; the protocol has both and neither can be served by a window that was
/// opened and forgotten.
///
/// A request whose URL the policy refuses opens nothing and says why. Refusing
/// loudly matters more here than elsewhere: silence is the failure mode this
/// whole module exists to end, and "the window did not open" must never again be
/// indistinguishable from "nobody was listening".
pub fn open(parent: &(impl IsA<gtk4::Widget> + Clone), request: &WindowRequest) -> Option<adw::Dialog> {
    let policy = webview_policy::evaluate(&request.url);
    if !policy.allowed {
        tracing::warn!(
            target: "webview",
            "refused to open {} (scheme {}, host {})",
            if request.url.len() > 120 { "a very long address" } else { &request.url },
            policy.scheme,
            policy.host,
        );
        return None;
    }

    // Ephemeral, deliberately: a `NetworkSession` built without a data
    // directory keeps its cookie jar in memory and writes nothing to disk.
    // ADR-012 already made Cordial's session store the desktop secret
    // service rather than a file; a `WebKitWebsiteDataManager`'s own cookie
    // jar on top of that would be a second copy of the same secret, on disk,
    // that this project spent a whole ADR getting *out* of a file. A fresh
    // session per `open()` call also settles the per-profile requirement
    // without any extra bookkeeping: Cordial runs one profile per process
    // (ADR-012's lock), so there is never a second window in this process for
    // one session to leak into.
    let network_session = webkit6::NetworkSession::new_ephemeral();
    if let Some(cookie_value) = &request.roblox_session_cookie {
        if let Some(cookie_manager) = network_session.cookie_manager() {
            let mut cookie = webkit6::soup::Cookie::new(".ROBLOSECURITY", cookie_value, ".roblox.com", "/", -1);
            cookie.set_secure(true);
            cookie.set_http_only(true);
            // The callback reports failure only, and reports it as a fact
            // with no value in it -- the one thing worth knowing here is
            // whether the session made it into the view, never what it was.
            cookie_manager.add_cookie(&cookie, gtk4::gio::Cancellable::NONE, |result| {
                if let Err(e) = result {
                    tracing::warn!(target: "webview", "could not seed the session cookie: {e}");
                }
            });
        }
    }

    if let (Some(theme), Some(cookies)) = (request.theme, network_session.cookie_manager()) {
        // Not `HttpOnly`: the page's own script is what reads it.
        let mut cookie = webkit6::soup::Cookie::new("RBXThemeOverride", theme, ".roblox.com", "/", -1);
        cookie.set_secure(true);
        cookies.add_cookie(&cookie, gtk4::gio::Cancellable::NONE, |result| {
            if let Err(e) = result {
                tracing::warn!(target: "webview", "could not set the page theme: {e}");
            }
        });
    }

    // Registered whatever `policy` said about the opening url: what matters is the
    // address a message arrives from, which is checked at that point, so a page
    // that navigates away loses the bridge (mocktail's `IsPrivilegedBridgeAllowed`).
    //
    // Through [`register_bridge`] because popups need the identical registration
    // ([`install_popup_handling`]).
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
    if console_log_enabled() {
        settings.set_enable_write_console_messages_to_stdout(true);
    }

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
    install_window_report(&view);

    // **A page opening a second window needs all of the above too.**
    // `window.open()` and `target="_blank"` fire WebKit's `create` signal,
    // which builds nothing and logs nothing unanswered.
    // [`install_popup_handling`] answers it.
    // `Clone::clone(parent)`, not `parent.clone()` -- `parent` is already a
    // reference, and `&T` is unconditionally `Clone` in its own right (a
    // trivial pointer copy), so `.clone()` on it resolves to *that* impl
    // before ever considering `T`'s. The explicit trait form pins `Self = T`
    // from the argument type instead, giving the owned widget `upcast` needs.
    install_popup_handling(&view, Clone::clone(parent).upcast(), request.user_agent.clone());

    // Whether the page decided it is running inside an app. roblox.com reads
    // that from the User-Agent, and the answer decides whether anything the page
    // does reaches the engine at all (#83): `Roblox.Hybrid.Bridge.isNative` is
    // `false` under the default desktop identity and `true` under the Android
    // hybrid one. Asked of every window, a couple of seconds after it finishes
    // loading because the page builds `Roblox.Hybrid` after its own scripts run,
    // and reported as a fact either way. A boolean read in the page's own world,
    // which is where `Roblox` lives; it carries no address and no account.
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

    // Whether this WebKitGTK build has WebAuthn, asked of a live page once per
    // process: without it a passkey account cannot finish sign-in, and the failure
    // is a silent exception in minified JS
    // (`docs/analysis/webview-surface.md` section 9).
    //
    // Do not polyfill `navigator.credentials.get`: the page would believe an
    // authenticator had been asked and had refused.
    view.connect_load_changed(|v, event| {
        if event != webkit6::LoadEvent::Finished {
            return;
        }
        static PROBED: std::sync::Once = std::sync::Once::new();
        PROBED.call_once(|| {
            // Two type names and a boolean, and deliberately nothing else. A
            // bare `typeof` cannot carry a session cookie, a one-time ticket
            // or an address, which matters because the page this runs on is
            // usually the sign-in page.
            const PROBE: &str = "[typeof PublicKeyCredential, typeof navigator.credentials, \
                String(window.isSecureContext)].join(' ')";
            // Run in a named script world rather than the page's own. A world
            // sees the real IDL bindings but not properties the page defined,
            // so `window.PublicKeyCredential = function () {}` in the page
            // cannot talk this diagnostic into reporting a capability the
            // build does not have. The distinction costs one argument and the
            // page in question is a sign-in page.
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

            // **`CORDIAL_WEBVIEW_BRIDGE_TEST=1`: make the page call the bridge**, to see
            // the JS-to-engine direction work without a signed-in click. The message takes
            // the same handler, policy, sink and `signalJavascriptCallback`; a working
            // chain prints `forwarded a bridge message`.
            //
            // It runs in the page's own world, where the bridge global is injected.
            //
            // `=hybrid` instead calls the page's own
            // `Roblox.Hybrid.Navigation.navigateToFeature` three seconds after the load,
            // which tests whether the page believes it is in an app (#83). The plain test
            // passes under any User-Agent.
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

            // **`CORDIAL_WEBVIEW_CLICK_PROBE=1`: script a `.click()` on the Servers list's
            // Join control** (issue #40), to tell a touch-only handler from a page that
            // never calls the bridge.
            //
            // Keep the scoping: only a leaf reading exactly "Join" whose ancestors carry
            // "of N people max". A looser match would click promotional or paid "Join"
            // buttons. It only dispatches `click`.
            //
            // The rows load after `load-changed == Finished`, and this binding cannot await
            // a Promise, so it retries from Rust: five attempts, 1.5 s apart, and a click
            // once sent is not retried.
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
                // Retries are scheduled from *inside* the completion callback,
                // once this attempt's result is known -- scheduling them
                // right after firing `evaluate_javascript` (which is
                // fire-and-forget) would race its own async result and could
                // schedule a follow-up attempt that clicks Join a second time
                // after the first attempt already succeeded.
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

    view.load_uri(&request.url);
    dialog.present(Some(parent));

    // Tracked for [`close_current`], and untracked again the moment this
    // dialog's own `closed` signal fires -- by any path, not only that
    // function's -- so a stale handle here never outlives the window it
    // names. Guarded by identity, not just by clearing unconditionally: a
    // second `open()` call that presented a newer dialog before this one
    // got around to closing must not have its entry erased by the older
    // dialog's own belated signal.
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

/// Take the page out of a web window that has closed, and then run `after`.
///
/// On Fedora 44 (GTK 4.22, libadwaita 1.9) the inside of a dialog drawn in an
/// `AdwWindow` outlives the dialog, even when all it holds is a label. The page
/// and its web process went on living in there.
///
/// Not from `closed` itself, which comes before the closing animation: the page
/// would go blank while it is still sliding away. And not from the unmap, where
/// taking out what has the focus makes GTK keep the empty dialog.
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
    try {{
      const h = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.{log};
      if (h) h.postMessage(text);
    }} catch (_) {{ /* the fix must never be the reason the page breaks */ }}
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

/// The probe adds a `post` helper and wraps `window.webkit.messageHandlers`
/// itself, so it has to run before the plain lookup below, and both live in
/// one script -- two separate `UserScript`s at the same injection point run
/// in registration order, but keeping the read-then-wrap sequencing in one
/// string is the only way to be sure the wrap happens first without relying
/// on that ordering guarantee. See [`bridge_probe_enabled`]'s doc for why
/// this exists and what it reports.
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
    value: (query) => handler.postMessage(JSON.parse(query)),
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
    value: (query) => handler.postMessage(JSON.parse(query)),
    enumerable: true, writable: false, configurable: false
  }});"#,
            a = BRIDGE_EXECUTE_ROBLOX,
        )
    }
}

/// The script every view needs, so `window.__globalRobloxAndroidBridge__` is in
/// a popup as it is in [`open`]'s window.
///
/// WebKitGTK only exposes
/// `window.webkit.messageHandlers.executeRoblox.postMessage(...)`. The page
/// instead calls
///
/// ```text
/// window.__globalRobloxAndroidBridge__.executeRoblox(jsonString)
/// ```
///
/// and without that global it concludes it is not in an app and follows an
/// ordinary link. It is one function taking a string, not an object with
/// methods. Adapted from mocktail
/// (`src/webview/webview_helper_policy.cc`, Apache-2.0).
///
/// `writable: false, configurable: false` so a page cannot replace the bridge;
/// a no-op when the handler is absent rather than a global that swallows calls.
/// Policy is still checked on every message, as this runs in the page's world.
///
/// **Never log the payload.**
///
/// The `if (!handler) return;` is not a race: `user-content-manager` is
/// construct-only, so handlers and scripts are registered before any document
/// exists.
fn bridge_shim() -> String {
    // Assembled and injected **before** `probe_prelude` below. The two used
    // to fight over `window.Roblox` when both were on -- `BRIDGE_PROBE` once
    // installed its own `get`/`set` pair on the same property -- but that
    // wrapping is gone (it found the `Roblox.Hybrid.Game.launchGame` contract
    // this file now implements directly, and keeping two independent
    // watchers on one page object after the contract was known was a trap
    // for the next person to touch this file, not a diagnostic worth
    // shipping). `probe_prelude` no longer touches `window.Roblox` at all,
    // so the ordering here is no longer load-bearing between the two; kept
    // as the injection order regardless, since there is no reason to change
    // it now that it does not matter.
    let hybrid_launch_prelude = hybrid_launch_prelude();
    let probe_prelude = probe_prelude();
    let bridge_object = bridge_object();
    format!(
        r#"(() => {{
  "use strict";
{hybrid_launch_prelude}
{probe_prelude}
  const handlers = window.webkit && window.webkit.messageHandlers;
  const handler = handlers && handlers.{a};
  if (!handler) {{ return; }}
  {bridge_object}
  try {{
    Object.defineProperty(window, "__globalRobloxAndroidBridge__", {{
      value: bridge, enumerable: true, writable: false, configurable: false
    }});
  }} catch (_) {{ /* a page may not replace the native bridge */ }}
}})();"#,
        a = BRIDGE_EXECUTE_ROBLOX,
    )
}

/// `CORDIAL_WEBVIEW_CONSOLE_LOG=1` -- ask WebKitGTK to write the page's own
/// `console.log`/`warn`/`error` to Cordial's stdout
/// (`enable-write-console-messages-to-stdout`).
///
/// Diagnostic only, for issue #40: if the Join button's own handler throws --
/// a missing global, a rejected promise -- the page's own console is the
/// fastest way to see that, faster than guessing at the bridge shape from
/// outside. Off by default because a page's console output is exactly the
/// kind of thing that can carry whatever the user was doing, unfiltered.
fn console_log_enabled() -> bool {
    std::env::var_os("CORDIAL_WEBVIEW_CONSOLE_LOG").is_some()
}

/// `CORDIAL_WEBVIEW_PRESS_PROBE=1` -- count press events reaching the page.
///
/// Diagnostic only, for issue #293: a press-and-hold security check that
/// would not respond at all. The probe reports what each frame can see about
/// its own input (pointer type, touch points, `PointerEvent` presence) and
/// counts `pointerdown`/`mousedown`/`touchstart` and their releases, with
/// the hold duration between them. Zero counts while a user is pressing
/// means the input never reached the page; a `pointerdown` that arrives
/// with no `touchstart` on a page that only binds touch events means the
/// challenge, not the window, is refusing the hold. Either way the answer is
/// a fact about the page, not a guess about it.
fn press_probe_enabled() -> bool {
    std::env::var_os("CORDIAL_WEBVIEW_PRESS_PROBE").is_some()
}

const PRESS_PROBE: &str = "cordialPressProbe";

/// [`press_probe_enabled`]'s script, as a `UserScript` injected at document
/// start into **every frame**, since a press-and-hold challenge is likely in a
/// cross-origin iframe. Each report carries the frame's `location.href` and
/// whether it is the top frame. It only reports, through [`PRESS_PROBE`], which
/// [`register_bridge`] registers only while the switch is on. The hold is timed
/// within the frame, so a short hold differs from one that never arrived.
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

/// Register the two bridge handler names and inject [`bridge_shim`] into
/// `user_content`. Shared between [`open`]'s own top-level view and
/// [`create_popup_view`], because a popup with no bridge handlers registered
/// is a popup a Roblox sign-in or payment flow cannot talk to -- the same
/// silent gap this whole module exists to end, one level down.
fn register_bridge(user_content: &webkit6::UserContentManager) {
    for handler in [BRIDGE_EXECUTE_ROBLOX, BRIDGE_ROBLOX_WK_HYBRID] {
        if !user_content.register_script_message_handler(handler, None) {
            tracing::warn!(target: "webview", "could not register the {handler} bridge handler");
        }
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
    if hybrid_launch_enabled() && !user_content.register_script_message_handler(HYBRID_LAUNCH_LOG, None) {
        tracing::warn!(target: "webview", "could not register the {HYBRID_LAUNCH_LOG} handler");
    }

    // **`TopFrame` is load-bearing.** It pairs with the origin check in
    // `forward_script_message`; changing one without the other opens a hole.
    //
    // `script-message-received` does not say which frame sent a message, so the
    // policy is evaluated against `view.uri()`, the top document's address. With
    // `TopFrame` that is the sender's by construction. With `AllFrames` any nested
    // frame, including a third party's, could post a command and be judged as
    // roblox.com (`docs/analysis/webview-surface.md` section 11). A bridge inside
    // an iframe would need per-frame origin attribution, which this API does not
    // obviously offer.
    //
    // `CORDIAL_WEBVIEW_BRIDGE_ALL_FRAMES=1` is diagnostic only, for finding out
    // whether something does live in a frame. It widens injection with **no**
    // origin attribution, so never ship it on.
    let frames = if std::env::var_os("CORDIAL_WEBVIEW_BRIDGE_ALL_FRAMES").is_some() {
        tracing::info!(
            target: "webview",
            "CORDIAL_WEBVIEW_BRIDGE_ALL_FRAMES=1: injecting the bridge shim into every \
             frame, diagnostic-only -- see register_bridge's doc before treating this as a fix"
        );
        webkit6::UserContentInjectedFrames::AllFrames
    } else {
        webkit6::UserContentInjectedFrames::TopFrame
    };
    user_content.add_script(&webkit6::UserScript::new(
        &bridge_shim(),
        frames,
        webkit6::UserScriptInjectionTime::Start,
        &[],
        &[],
    ));
    // The press probe is a separate script, and deliberately `AllFrames`
    // regardless of `frames` above: it only reports, and the frame it is
    // blind to is the one the measurement is about. Diagnostic only, and
    // only while `CORDIAL_WEBVIEW_PRESS_PROBE` is set.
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

/// Wire `script-message-received` on `user_content` to [`forward_script_message`]
/// for both handler names, reporting bridge messages that arrive on `view`.
/// Split out from [`register_bridge`] because this half needs `view` itself
/// (to know which page a message came from), which does not exist yet when
/// `register_bridge` has to run -- `user-content-manager` is a construct-only
/// property, so the manager and its handlers must be finished before
/// `WebView::builder().build()`, and this half can only run after it.
fn wire_bridge_messages(user_content: &webkit6::UserContentManager, view: &webkit6::WebView) {
    // Weakly: the view owns this manager, so a strong reference back would mean
    // neither is ever freed.
    for (name, handler) in [
        (BRIDGE_EXECUTE_ROBLOX, BridgeHandler::ExecuteRoblox),
        (BRIDGE_ROBLOX_WK_HYBRID, BridgeHandler::RobloxWkHybrid),
    ] {
        let bridge_view = view.downgrade();
        user_content.connect_script_message_received(Some(name), move |_manager, value| {
            if let Some(view) = bridge_view.upgrade() {
                forward_script_message(&view, value, handler);
            }
        });
    }
    // The probe's own channel. Printed directly and unconditionally once a
    // message arrives -- [`bridge_probe_enabled`] is already the opt-in, the
    // same way `CORDIAL_WEBVIEW_CONSOLE_LOG` is its own gate, so there is no
    // second flag to check here.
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
// #293 took a round trip to learn the reporter's GPU, which variables changed
// anything, and that the page had accepted the hold and then been refused.
// None of that needed an opt-in. What follows runs for every window `open`
// builds, prints no query string, cookie or page text, and touches nothing
// inside the page: presses are counted from GTK's side, because the challenge
// pages look for injected script (HUMAN's own documentation says so), and an
// instrument that changes the verdict is not one. The in-page probe
// ([`press_probe_enabled`]) stays opt-in for that reason.

/// One web window's account of itself, printed as one line when it closes.
#[derive(Default)]
struct WindowReport {
    opened: Option<std::time::Instant>,
    presses: u32,
    releases: u32,
    held_since: Option<std::time::Instant>,
    longest_hold: std::time::Duration,
    bridge: Vec<(String, u32)>,
    hosts: Vec<(String, u32)>,
    refused: Vec<(String, u32)>,
    blocked: u32,
    unresponsive: u32,
    ended: Option<String>,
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

fn bump(list: &mut Vec<(String, u32)>, key: String) {
    match list.iter_mut().find(|(k, _)| *k == key) {
        Some(entry) => entry.1 += 1,
        None => list.push((key, 1)),
    }
}

fn counted(list: &[(String, u32)], cap: usize) -> String {
    if list.is_empty() {
        return "none".into();
    }
    let mut shown: Vec<String> =
        list.iter().take(cap).map(|(k, n)| if *n > 1 { format!("{k} x{n}") } else { k.clone() }).collect();
    if list.len() > cap {
        shown.push(format!("{} more", list.len() - cap));
    }
    shown.join(", ")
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
fn install_window_report(view: &webkit6::WebView) {
    REPORT.with(|r| {
        *r.borrow_mut() = Some(WindowReport { opened: Some(std::time::Instant::now()), ..Default::default() })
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
    });

    // Capture phase and always `Proceed`: it sees each press before WebKit
    // does and never keeps one from it. This is what separates "the press
    // never reached the window" from "WebKit had it and nothing visible
    // happened", which in #293 took a second report to ask.
    let presses = gtk4::EventControllerLegacy::new();
    presses.set_propagation_phase(gtk4::PropagationPhase::Capture);
    presses.connect_event(|_, event| {
        use gtk4::gdk::EventType;
        match event.event_type() {
            EventType::ButtonPress | EventType::TouchBegin => report(|r| {
                r.presses += 1;
                r.held_since = Some(std::time::Instant::now());
            }),
            EventType::ButtonRelease | EventType::TouchEnd => report(|r| {
                r.releases += 1;
                if let Some(at) = r.held_since.take() {
                    r.longest_hold = r.longest_hold.max(at.elapsed());
                }
            }),
            _ => {}
        }
        glib::Propagation::Proceed
    });
    view.add_controller(presses);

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

    // Host and masked path, never the query: a sign-in address can carry a
    // one-time ticket. An answer outside 2xx/3xx is printed as it happens,
    // because "the page answered and the server refused it" (Sober #2413's
    // 403 from `challenge/v1/continue`) is the line that ends a diagnosis.
    view.connect_resource_load_started(|_, resource, request| {
        let uri = request.uri().map(|u| u.to_string()).unwrap_or_default();
        let host = host_of(&uri);
        if host.is_empty() {
            return;
        }
        let place = format!("{host}{}", webview_policy::loggable_path(&uri));
        resource.connect_finished({
            let place = place.clone();
            move |r| {
                // 0 is a load that failed, and `failed` has already said so.
                let status = r.response().map(|resp| resp.status_code()).unwrap_or(0);
                if status == 0 {
                    return;
                }
                report(|rep| bump(&mut rep.hosts, host.clone()));
                if !(200..400).contains(&status) {
                    tracing::info!(target: "webview", "request answered {status}: {place}");
                    report(|rep| bump(&mut rep.refused, format!("{status} {place}")));
                }
            }
        });
        resource.connect_failed(move |_, err| {
            // A page abandoning its own request is not a failure worth a line.
            if err.matches(webkit6::NetworkError::Cancelled) {
                return;
            }
            tracing::info!(target: "webview", "request failed: {place}: {err}");
            report(|rep| bump(&mut rep.refused, format!("failed {place}")));
        });
    });
}

/// Print [`WindowReport`] as one line and end it. The line a maintainer
/// reads first: how long, whether presses arrived, what the page told the
/// app, what the server refused.
fn finish_window_report() {
    let Some(r) = REPORT.with(|r| r.borrow_mut().take()) else { return };
    let open_s = r.opened.map(|t| t.elapsed().as_secs()).unwrap_or(0);
    let process = match (&r.ended, r.unresponsive) {
        (Some(reason), _) => format!("ended ({reason})"),
        (None, 0) => "responsive throughout".into(),
        (None, n) => format!("stopped responding {n} time(s)"),
    };
    tracing::info!(
        target: "webview",
        "window summary: open {open_s} s; presses reaching the view {} (released {}, \
         longest hold {:.1} s); bridge: {}; refused: {}; blocked navigations {}; web process {}; \
         hosts: {}",
        r.presses,
        r.releases,
        r.longest_hold.as_secs_f32(),
        counted(&r.bridge, 12),
        counted(&r.refused, 8),
        r.blocked,
        process,
        counted(&r.hosts, 10),
    );
}

/// Approve or refuse a navigation, or a request for a new window, against
/// [`webview_policy::evaluate`]. On every view, [`open`]'s and each popup's, so
/// a redirect or `window.open()` is judged as strictly as a first load.
///
/// `NewWindowAction` is checked here as well as in `create`
/// ([`install_popup_handling`]), so a refused popup leaves a log line.
/// `INFERRED`, from WebKit's documentation: an unanswered decision defaults to
/// `use`.
fn install_navigation_policy(view: &webkit6::WebView) {
    view.connect_decide_policy(|_, decision, kind| {
        // `Response` decisions (whether to render a fetched response inline
        // or hand it off, e.g. as a download) were never even logged before
        // this branch -- the function fell straight through to `return
        // false` below, which is why a join implemented as "navigate to a
        // launcher URL and inspect what comes back" would have left no trace
        // at all. Reported under [`nav_probe_enabled`] only; the decision
        // itself (`false`, WebKitGTK's own documented default) is
        // unchanged -- this is visibility, not a new policy.
        if nav_probe_enabled() && kind == webkit6::PolicyDecisionType::Response {
            if let Some(resp) = decision.downcast_ref::<webkit6::ResponsePolicyDecision>() {
                let uri = resp.response().and_then(|r| r.uri()).map(|u| u.to_string()).unwrap_or_default();
                let status = resp.response().map(|r| r.status_code());
                tracing::info!(
                    target: "webview",
                    "nav probe (CORDIAL_WEBVIEW_NAV_PROBE=1): decide-policy Response \
                     uri={uri} status={status:?}"
                );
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
        let verdict = webview_policy::evaluate(&uri);
        if verdict.allowed {
            // The refused branch below has always logged unconditionally --
            // AGENTS.md's rule that a refusal must never look like silence.
            // An *allowed* navigation had no equivalent, so a join that
            // navigates somewhere Cordial's own policy happily accepts (its
            // own `roblox.com` origin, say, via a URL this file never
            // thought to name) would still look exactly like nothing
            // happened. Gated because most navigations are unremarkable and
            // logging all of them unconditionally would just be noise on
            // every ordinary page load.
            if nav_probe_enabled() {
                tracing::info!(
                    target: "webview",
                    "nav probe (CORDIAL_WEBVIEW_NAV_PROBE=1): decide-policy {kind:?} \
                     ALLOWED uri={uri}"
                );
            }
            decision.use_();
        } else {
            let what = if kind == webkit6::PolicyDecisionType::NewWindowAction {
                "opening a new window"
            } else {
                "navigation"
            };
            // The path too: "scheme about host none" could not say whether a
            // refused `about:` address was `srcdoc`, `blank#...` or something
            // else, and that was the whole question when a sign-in check kept
            // failing (see `webview_policy::evaluate`).
            // `loggable_path` drops the query and fragment and masks
            // identifiers, so this carries no ticket.
            report(|r| r.blocked += 1);
            tracing::warn!(
                target: "webview",
                "blocked {what} to scheme {} host {} path {}",
                verdict.scheme,
                verdict.host,
                webview_policy::loggable_path(&uri)
            );
            decision.ignore();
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

fn install_nav_probe(view: &webkit6::WebView) {
    if !nav_probe_enabled() {
        return;
    }
    // Confirms the premise [`install_scheme_probe`] relies on: that *this*
    // view answers to the same `WebContext` the scheme handlers are
    // registered on, so "no scheme request arrived" means the page never
    // tried one rather than that this file registered a handler on a
    // context nothing here actually uses. Compared by pointer identity
    // (`ToGlibPtr`) rather than trusting a language-level `==`, since
    // nothing in this file had previously checked whether `WebContext`
    // implements that meaningfully.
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
        let uri = v.uri().map(|u| u.to_string()).unwrap_or_default();
        tracing::info!(
            target: "webview",
            "nav probe (CORDIAL_WEBVIEW_NAV_PROBE=1): load-changed {event:?} uri={uri}"
        );
    });
    // One subresource can fire many of these (a redirect chain, a retried
    // fetch), so each request gets its own `uri` captured into its own
    // `finished`/`failed` closures rather than re-reading `resource.uri()`
    // later -- WebKit reuses the same `WebResource` object across a
    // redirect and updates its `uri` property in place, which would report
    // the *final* address for a request that actually started somewhere
    // this file needed to see.
    view.connect_resource_load_started(|_v, resource, request| {
        let uri = request.uri().map(|u| u.to_string()).unwrap_or_default();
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
                let uri = request.uri().map(|u| u.to_string()).unwrap_or_default();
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

/// Answer WebKit's `create` signal, fired by `window.open()` or a
/// `target="_blank"` link. Unanswered, the default builds nothing and logs
/// nothing. A sign-in or payment popup needs the same bridge and policy as a
/// top-level window.
///
/// Modelled on mocktail's `OnCreatePopup`/`CreateSurface`
/// (`third_party/mocktail-webview/mocktail_webview_helper.cc`, Apache-2.0),
/// which wires `create`, `ready-to-show` and `close` and reuses its own view
/// construction, as [`create_popup_view`] does.
///
/// `chrome_parent` is what [`open`] presents its dialog against; libadwaita
/// stacks further dialogs on it without transient-for bookkeeping.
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

/// Build the view, dialog and bridge for one `window.open()` popup, and present
/// it when WebKit says it is ready.
///
/// `related_view`, not a fresh `NetworkSession`: a popup must share the parent's
/// cookie jar to be usable for sign-in or payment. mocktail's `CreateSurface`
/// does the same and asserts the session matches.
///
/// The user agent is set explicitly; nothing here has measured whether it would
/// be inherited.
///
/// Not presented at once: the view has not navigated or been sized yet.
/// `ready-to-show` is the signal, as in mocktail's `OnReadyToShow`.
fn create_popup_view(
    parent_view: &webkit6::WebView,
    chrome_parent: gtk4::Widget,
    user_agent: Option<String>,
) -> webkit6::WebView {
    let user_content = webkit6::UserContentManager::new();
    register_bridge(&user_content);

    // No `.settings(&settings)` construct property here, unlike [`open`]'s own
    // view -- mocktail's `CreateSurface` never passes one at construction
    // either, for a related or an unrelated view; it applies its equivalent
    // (`ConfigureWebView`) to `webkit_web_view_get_settings()` afterwards in
    // both cases. Matched here rather than risk an untested interaction
    // between `related-view` and a `settings` construct property this crate
    // never had reason to try before.
    let view = webkit6::WebView::builder()
        .related_view(parent_view)
        .user_content_manager(&user_content)
        .hexpand(true)
        .vexpand(true)
        .build();
    // Fully qualified, because `settings()` is ambiguous on a `WebView`: GTK's
    // `WidgetExt` offers one returning `gtk::Settings` and WebKit's `WebViewExt`
    // offers this one returning `Option<webkit6::Settings>`. Left bare it fails
    // to compile with E0034, and the `Some(..)` pattern below only makes sense
    // for the WebKit one.
    if let Some(settings) = webkit6::prelude::WebViewExt::settings(&view) {
        settings.set_enable_developer_extras(false);
        if let Some(ua) = &user_agent {
            settings.set_user_agent(Some(ua));
        }
        if console_log_enabled() {
            settings.set_enable_write_console_messages_to_stdout(true);
        }
    }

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

    // WebKit keeps the reference its `create` signal returns in a plain pointer
    // and never drops it (`webkitWebViewCreateNewPage`, 2.54), so the view, and
    // the page in it, would outlive the window. Dropping it here instead would
    // be one too many the day WebKit does.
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
        dialog.present(Some(&chrome_parent));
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

    /// The struct is filled from the engine's own keys, so a field quietly
    /// changing meaning would be a real bug. This only pins the defaults, which
    /// are the conservative ones: no chrome hidden, no domain forced, no back
    /// button, which is what an empty request should produce.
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
        // Same reasoning: no invented User-Agent, only one actually computed
        // and threaded through by the caller.
        assert!(r.user_agent.is_none());
    }

    /// `open()` itself needs a live GTK/Wayland display to construct a
    /// `WebKitWebView` and is not exercised here for the same reason no test
    /// in this file has ever called it: `cargo test` runs headless, with no
    /// compositor for `gtk::init` to attach to. The two bridge handler names
    /// are pinned on their own, because a typo here silently produces a page
    /// that can call `window.webkit.messageHandlers.executeRoblox` and get
    /// nothing back with no error anywhere -- the exact failure mode this
    /// whole module exists to end.
    #[test]
    fn the_bridge_handler_names_match_mocktails() {
        assert_eq!(BRIDGE_EXECUTE_ROBLOX, "executeRoblox");
        assert_eq!(BRIDGE_ROBLOX_WK_HYBRID, "RobloxWKHybrid");
    }

    /// `forward_script_message`'s malformed-command log names a handler by
    /// this, so a typo here would make the log lie about which contract a
    /// bad message arrived on -- pinned the same way the constants above are.
    #[test]
    fn bridge_handler_name_matches_its_registered_handler() {
        assert_eq!(BridgeHandler::ExecuteRoblox.name(), BRIDGE_EXECUTE_ROBLOX);
        assert_eq!(BridgeHandler::RobloxWkHybrid.name(), BRIDGE_ROBLOX_WK_HYBRID);
    }

    /// Pure-function coverage for the one part of [`register_bridge`] that
    /// does not need a live display: the shim text itself still installs the
    /// global the page actually calls, under the handler name WebKitGTK's
    /// `postMessage` is registered against.
    #[test]
    fn the_bridge_shim_installs_the_android_bridge_global() {
        let shim = bridge_shim();
        assert!(shim.contains("__globalRobloxAndroidBridge__"));
        assert!(shim.contains(BRIDGE_EXECUTE_ROBLOX));
    }
}
