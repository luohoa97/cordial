//! Roblox's in-experience web window, and the protocol the engine drives it
//! with: account settings, buying Robux and other links the client keeps inside
//! itself. With nobody answering, those buttons silently do nothing.
//!
//! The protocol's names come from getters on `WebViewProtocol` in the running
//! build. **Ask it; do not hardcode them**: a renamed `"url"` key would open a
//! window with no address. Messages travel on the `MessageBus` that deep links
//! use (`docs/analysis/webview-surface.md`, "The transport").
//!
//! The bus callback and `Connection` classes are registered by
//! `native/clipboard.cpp`. **This module must not register them again**: a second
//! registration overwrites the first and silently breaks the clipboard
//! subscription.
//!
//! [`find_bus_natives`] and [`report_bus_natives`] are an early diagnostic;
//! [`arm`] subscribes later, once the AGDK handle exists.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::OnceLock;

/// The class the whole protocol hangs off.
pub const CLASS: &str = "com/roblox/protocols/webview/WebViewProtocol";

/// The `MessageBus` class, for the close-handshake calls below.
const BUS: &str = "com/roblox/universalapp/messagebus/MessageBus";

/// The `String` getters worth reading, by the native that answers each. The two
/// `getFFlag...` natives return `boolean` and `signalJavascriptCallback` takes an
/// argument, so neither belongs here.
const STRING_GETTERS: &[(&str, &str)] = &[
    ("protocol", "getProtocolName"),
    // Message identifiers: what the engine will ask for.
    ("open-window", "getOpenWindowId"),
    ("close-window", "getCloseWindowId"),
    ("mutate-window", "getMutateWindowId"),
    ("handle-window-close", "getHandleWindowCloseId"),
    ("is-available", "getIsAvailableId"),
    // Payload keys: where to find things inside a message.
    ("key:url", "getUrlKey"),
    ("key:title", "getTitleKey"),
    ("key:window-type", "getWindowTypeKey"),
    ("key:search-params", "getSearchParamsKey"),
    ("key:search-type", "getSearchTypeKey"),
    ("key:is-visible", "getIsVisibleKey"),
    ("key:hide-header", "getHideHeaderKey"),
    ("key:back-button-visible", "getBackButtonVisibleKey"),
    ("key:show-domain-as-title", "getShowDomainAsTitleKey"),
    ("key:available", "getAvailableKey"),
];

/// A getter's answer, or why it could not be had.
pub struct Vocabulary {
    pub entries: Vec<(&'static str, String)>,
    pub missing: Vec<&'static str>,
}

/// Read the protocol's vocabulary out of the running engine.
///
/// `symbol` resolves a JNI native by name. A getter that is not exported is
/// recorded rather than fatal, since Roblox adds and removes these between builds.
pub fn read_vocabulary(mut symbol: impl FnMut(&str) -> Option<*mut c_void>) -> Vocabulary {
    let mut entries = Vec::new();
    let mut missing = Vec::new();
    for (label, getter) in STRING_GETTERS {
        let name = format!("Java_com_roblox_protocols_webview_WebViewProtocol_{getter}");
        match symbol(&name) {
            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            Some(f) => match unsafe { cordial_linker_sys::game_activity::call_static_ret_string(f, CLASS) } {
                Ok(v) => entries.push((*label, v)),
                // Not an entry, or the text of the error would be used as a name.
                // Said here because `missing` is for the ones not exported.
                Err(e) => tracing::warn!(target: "webview", "{getter} failed: {e}"),
            },
            None => missing.push(*getter),
        }
    }
    Vocabulary { entries, missing }
}

/// Print what was read: the only record of what a given build's names are.
pub fn report(v: &Vocabulary) {
    if v.entries.is_empty() && v.missing.is_empty() {
        tracing::warn!(target: "webview", "WebViewProtocol is not exported by this build");
        return;
    }
    tracing::debug!(target: "webview", "protocol vocabulary, read from the engine");
    for (label, value) in &v.entries {
        tracing::debug!(target: "webview", "{label:<26} {value}");
    }
    if !v.missing.is_empty() {
        tracing::warn!(target: "webview", "not exported by this build: {}", v.missing.join(", "));
    }
}

/// The two `com/roblox/universalapp/messagebus/MessageBus` natives that
/// receiving `openWindow` needs, found or not, by the same symbol lookup
/// [`read_vocabulary`] already uses.
pub struct BusNatives {
    pub get_message_id: bool,
    pub do_subscribe_raw: bool,
}

/// Resolve `MessageBus.getMessageId` and `MessageBus.doSubscribeRaw`.
pub fn find_bus_natives(mut symbol: impl FnMut(&str) -> Option<*mut c_void>) -> BusNatives {
    BusNatives {
        get_message_id: symbol("Java_com_roblox_universalapp_messagebus_MessageBus_getMessageId").is_some(),
        do_subscribe_raw: symbol("Java_com_roblox_universalapp_messagebus_MessageBus_doSubscribeRaw").is_some(),
    }
}

/// Print what [`find_bus_natives`] found. It runs before `nativeRetryInit`, when
/// there is no app bridge to subscribe against; [`arm`] does that later.
pub fn report_bus_natives(n: &BusNatives) {
    tracing::debug!(
        target: "webview",
        "MessageBus.getMessageId exported: {}",
        n.get_message_id
    );
    tracing::debug!(
        target: "webview",
        "MessageBus.doSubscribeRaw exported: {}",
        n.do_subscribe_raw
    );
    if n.get_message_id && n.do_subscribe_raw {
        tracing::debug!(target: "webview", "both natives are present; openWindow is subscribed later, from arm()");
    }
}

// The C++ half is `native/clipboard.cpp`, which keeps one `Subscription` per
// message id, so this subscription and the clipboard's live independently.
unsafe extern "C" {
    fn cordial_messagebus_subscribe(
        f: *mut c_void,
        message_id: *const c_char,
        sink: Option<extern "C" fn(*const c_char)>,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
    fn cordial_messagebus_connection_ptr(message_id: *const c_char) -> i64;
    fn cordial_messagebus_is_connected(
        f: *mut c_void,
        ptr: i64,
        out_connected: *mut c_int,
        err: *mut c_char,
        n: usize,
    ) -> c_int;
}

fn take_err(err: Vec<u8>) -> String {
    let end = err.iter().position(|&b| b == 0).unwrap_or(err.len());
    String::from_utf8_lossy(&err[..end]).into_owned()
}

// `cordial_build_user_agent` hands Rust the bytes that fill
// `InitParams.userAgent`, so the web view and `setWebviewUserAgent` present the
// client the engine already reported rather than a recomputation that could drift.

unsafe extern "C" {
    fn cordial_build_user_agent(buf: *mut c_char, n: usize) -> usize;
    fn cordial_base_url(buf: *mut c_char, n: usize) -> usize;
}

/// The base URL `InitParams.baseURL` carries. Read back out of the native side
/// so a test can hold it to the real client's, which the capture shows with a
/// trailing slash (#2).
pub fn base_url() -> Option<String> {
    let mut buf = vec![0u8; 256];
    // SAFETY: `cordial_base_url` is statically linked beside
    // `cordial_build_user_agent` (native/init_params.cpp); the buffer outlives
    // the call.
    let len = unsafe { cordial_base_url(buf.as_mut_ptr() as *mut c_char, buf.len()) };
    if len == 0 || len >= buf.len() {
        return None;
    }
    std::str::from_utf8(&buf[..len]).ok().map(str::to_string)
}

/// The exact `User-Agent` `InitParams.userAgent` was built with. `None` if it
/// does not fit the buffer or is not UTF-8.
pub fn user_agent() -> Option<String> {
    let mut buf = vec![0u8; 2048];
    // SAFETY: `cordial_build_user_agent` is statically linked into this
    // binary via `cordial_jni_shim` (native/init_params.cpp); the buffer
    // outlives the call.
    let len = unsafe { cordial_build_user_agent(buf.as_mut_ptr() as *mut c_char, buf.len()) };
    if len == 0 || len >= buf.len() {
        return None;
    }
    std::str::from_utf8(&buf[..len]).ok().map(str::to_string)
}

// ------------------------------------------------------------- opening it
//
// Turns the engine's JSON into what `cordial_window::webview::open` takes.

/// The JSON keys this build's engine uses for an `openWindow` message, built only
/// by [`OpenWindowKeys::from_vocabulary`] so none of them can be a guess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenWindowKeys {
    pub url: String,
    pub title: String,
    pub hide_header: String,
    pub back_button_visible: String,
    pub show_domain_as_title: String,
}

impl OpenWindowKeys {
    /// `Err` names every missing getter, not just the first.
    pub fn from_vocabulary(v: &Vocabulary) -> Result<Self, Vec<&'static str>> {
        let get = |label: &'static str| v.entries.iter().find(|(l, _)| *l == label).map(|(_, value)| value.clone());
        let fields: [(&'static str, Option<String>); 5] = [
            ("key:url", get("key:url")),
            ("key:title", get("key:title")),
            ("key:hide-header", get("key:hide-header")),
            ("key:back-button-visible", get("key:back-button-visible")),
            ("key:show-domain-as-title", get("key:show-domain-as-title")),
        ];
        let missing: Vec<&'static str> = fields.iter().filter(|(_, v)| v.is_none()).map(|(label, _)| *label).collect();
        if !missing.is_empty() {
            return Err(missing);
        }
        Ok(OpenWindowKeys {
            url: fields[0].1.clone().expect("checked above"),
            title: fields[1].1.clone().expect("checked above"),
            hide_header: fields[2].1.clone().expect("checked above"),
            back_button_visible: fields[3].1.clone().expect("checked above"),
            show_domain_as_title: fields[4].1.clone().expect("checked above"),
        })
    }
}

/// An `openWindow` request, parsed. This crate's own type rather than
/// `cordial_window::webview::WindowRequest`, so it builds and tests without
/// `webkitgtk6.0-devel` when the `webview` feature is off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenWindowRequest {
    pub url: String,
    pub title: Option<String>,
    pub hide_header: bool,
    pub back_button_visible: bool,
    pub show_domain_as_title: bool,
    /// Whether the window needs the app's native bridge. The parser never sets
    /// it; whoever knows what the window is for does. See
    /// [`native_bridge_user_agent`] (#83).
    pub native_bridge: bool,
}

/// Parse one `openWindow` payload against this build's own key names.
///
/// A missing or empty `url` is refused rather than opening a blank window. Absent
/// booleans are `false`, so Cordial invents nothing the engine did not send.
pub fn parse_open_window(json: &str, keys: &OpenWindowKeys) -> Result<OpenWindowRequest, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("openWindow payload is not JSON: {e}"))?;
    let object = value.as_object().ok_or_else(|| "openWindow payload is not a JSON object".to_string())?;
    let url = object
        .get(&keys.url)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("openWindow payload has no non-empty {:?} field", keys.url))?;
    let flag = |key: &str| object.get(key).and_then(|v| v.as_bool()).unwrap_or(false);
    Ok(OpenWindowRequest {
        url: url.to_string(),
        title: object.get(&keys.title).and_then(|v| v.as_str()).map(str::to_string),
        hide_header: flag(&keys.hide_header),
        back_button_visible: flag(&keys.back_button_visible),
        show_domain_as_title: flag(&keys.show_domain_as_title),
        native_bridge: false,
    })
}

/// The largest `.ROBLOSECURITY` value this window will accept. Cordial's own
/// bound: a bearer token headed for a `Set-Cookie` header needs a ceiling.
pub const MAX_ROBLOSECURITY_COOKIE_BYTES: usize = 4096;

/// Whether `byte` is an RFC 6265 `cookie-octet`.
fn is_cookie_octet(byte: u8) -> bool {
    byte == 0x21
        || (0x23..=0x2b).contains(&byte)
        || (0x2d..=0x3a).contains(&byte)
        || (0x3c..=0x5b).contains(&byte)
        || (0x5d..=0x7e).contains(&byte)
}

/// Pull `.ROBLOSECURITY`'s value out of one jar.
///
/// Derived from mocktail's `webview_roblox_cookie.cc`
/// (`PrepareWebViewRobloxCookie`), Copyright 2026 komaruworld, Apache-2.0; see
/// `NOTICE` and `third_party/mocktail-webview/`. The character check must stay:
/// the value goes into a `Set-Cookie` header WebKit sends over the wire, so a
/// byte outside `cookie-octet` is a header-injection surface.
pub fn extract_roblosecurity(jar: &str) -> Result<String, &'static str> {
    for pair in jar.split(';') {
        let Some((name, value)) = pair.trim().split_once('=') else { continue };
        if name != ".ROBLOSECURITY" {
            continue;
        }
        if value.is_empty() {
            return Err(".ROBLOSECURITY is present but empty");
        }
        if value.len() > MAX_ROBLOSECURITY_COOKIE_BYTES {
            return Err(".ROBLOSECURITY is larger than this window will accept");
        }
        if !value.bytes().all(is_cookie_octet) {
            return Err(".ROBLOSECURITY contains a byte outside cookie-octet");
        }
        return Ok(value.to_string());
    }
    Err("no .ROBLOSECURITY pair in this jar")
}

/// The engine's cookies that name this device rather than the account, with
/// whether the page's own script must not see them. `document.cookie` lists the
/// first two on roblox.com; the third was never seen there, so it is kept from
/// script.
const DEVICE_COOKIES: [(&str, bool); 3] =
    [("RBXEventTrackerV2", false), ("GuestData", false), ("RBXAppDeviceIdentifier", true)];

/// The [`DEVICE_COOKIES`] in one jar, as name, value and `HttpOnly`.
///
/// Android copies the engine's cookies into its WebView, signed out as well
/// (`OnSetCookieHandlerImpl: Updated WebViewCookieHandler` in `docs/traces/`).
/// Without them the page makes up a second device identity, so a security check
/// is answered by a different device from the one the engine signs in as. The
/// character check is [`extract_roblosecurity`]'s, plus a space: Roblox puts one
/// in two of the three (`CreateDate=<date> <time>`), and it cannot end a header.
pub fn extract_device_cookies(jar: &str) -> Vec<(&'static str, String, bool)> {
    let pairs: Vec<(&str, &str)> = jar.split(';').filter_map(|pair| pair.trim().split_once('=')).collect();
    DEVICE_COOKIES
        .iter()
        .filter_map(|&(name, http_only)| {
            let (_, value) = pairs.iter().find(|(n, _)| *n == name)?;
            let usable = !value.is_empty()
                && value.len() <= MAX_ROBLOSECURITY_COOKIE_BYTES
                && value.bytes().all(|b| b == b' ' || is_cookie_octet(b));
            usable.then(|| (name, value.to_string(), http_only))
        })
        .collect()
}

/// The signed-in session's `.ROBLOSECURITY` for the profile at `dir`, `None` if
/// signed out or unreadable, and [`extract_device_cookies`] beside it. One call,
/// because it asks the engine for its whole jar, or the store if that is empty,
/// which can be a Secret Service round trip.
///
/// Not called from [`on_open_window`], whose thread may be neither allowed to
/// block for that long (up to five seconds) nor to call back into the engine.
///
/// Never logs the value, only [`extract_roblosecurity`]'s fixed error strings.
pub fn roblox_cookies(dir: &std::path::Path) -> (Option<String>, Vec<(&'static str, String, bool)>) {
    let jars = crate::cookies::current(dir);
    let Some((_, jar)) = jars.iter().find(|(host, _)| host == "roblox.com" || host == ".roblox.com") else {
        return (None, Vec::new());
    };
    let session = match extract_roblosecurity(jar.expose()) {
        Ok(value) => Some(value),
        Err(reason) => {
            tracing::warn!(target: "webview", "stored session is unusable for the web window: {reason}");
            None
        }
    };
    (session, extract_device_cookies(jar.expose()))
}

/// What presents a parsed request as a window. `bin/load/`'s
/// `install_webview_presenter` installs one after [`arm`]: it marshals onto the
/// GTK thread, fetches the cookies with [`roblox_cookies`] and calls
/// `cordial_window::webview::open`.
type Presenter = dyn Fn(OpenWindowRequest) + Send + Sync;
static PRESENTER: OnceLock<std::sync::Arc<Presenter>> = OnceLock::new();

/// Install the presenter [`on_open_window`] hands parsed requests to. Only the
/// first call takes effect; a later one is logged.
pub fn set_presenter(f: impl Fn(OpenWindowRequest) + Send + Sync + 'static) {
    if PRESENTER.set(std::sync::Arc::new(f)).is_err() {
        tracing::debug!(target: "webview", "set_presenter called twice; the first presenter installed is the one in effect");
    }
}

/// Closes the open window when the engine decides it should. A callback like the
/// presenter, because nothing here may safely touch a GTK object.
type CloseHandler = dyn Fn() + Send + Sync;
static CLOSE_HANDLER: OnceLock<std::sync::Arc<CloseHandler>> = OnceLock::new();

/// Install the handler [`on_close_window`] calls. Only the first call takes
/// effect.
pub fn set_close_handler(f: impl Fn() + Send + Sync + 'static) {
    if CLOSE_HANDLER.set(std::sync::Arc::new(f)).is_err() {
        tracing::debug!(target: "webview", "set_close_handler called twice; keeping the first handler installed");
    }
}

/// The sink for the engine publishing `close-window`'s bus id.
///
/// **The engine does not publish this for a join**, so [`route_as_hybrid_launch`]
/// closes the window itself (`docs/analysis/webview-surface.md` section 13). It
/// does in other cases, such as a sign-in challenge it gives up on. The payload
/// is not parsed: there is only ever one window.
extern "C" fn on_close_window(_json: *const c_char) {
    tracing::info!(target: "webview", "closeWindow message arrived from the engine; closing the open web window");
    match CLOSE_HANDLER.get() {
        Some(close) => close(),
        None => tracing::warn!(
            target: "webview",
            "no close handler installed (arm() ran before install_webview_presenter, \
             or the `webview` feature is off); the window the engine asked to close will stay open"
        ),
    }
}

/// Drive the installed presenter directly with `url`, bypassing the engine and
/// [`parse_open_window`]: a real `openWindow` needs a click in signed-in UI, and
/// synthesising compositor input is ruled out.
///
/// Only for `bin/load/` under `CORDIAL_WEBVIEW_TEST`, which must stay off by
/// default. [`cordial_window::webview_policy::evaluate`] still applies, and the
/// chrome is set so a screenshot cannot mistake it for a real window.
pub fn dev_trigger_open_window(url: String) {
    match PRESENTER.get() {
        Some(present) => present(synthetic_open_window_request(url)),
        None => tracing::warn!(
            target: "webview",
            "CORDIAL_WEBVIEW_TEST set, but no presenter is installed yet; nothing to \
             drive"
        ),
    }
}

/// The request [`dev_trigger_open_window`] hands to the presenter, split out so a
/// test can pin its shape without touching the process-global `PRESENTER`.
fn synthetic_open_window_request(url: String) -> OpenWindowRequest {
    // The same screen-based decision a real `openWindow` gets.
    // `CORDIAL_WEBVIEW_TEST_NATIVE=1` forces it on, to compare one page both
    // ways (#83).
    let screen = cordial_linker_sys::game_activity::last_app_ready();
    let native_bridge = std::env::var_os("CORDIAL_WEBVIEW_TEST_NATIVE").is_some_and(|v| v != "0")
        || needs_native_bridge(screen.as_deref(), &url);
    tracing::info!(
        target: "webview",
        "synthetic openWindow: engine screen {}, native bridge {native_bridge}",
        screen.as_deref().unwrap_or("(none yet)")
    );
    OpenWindowRequest {
        url,
        title: Some("CORDIAL_WEBVIEW_TEST".to_string()),
        hide_header: false,
        back_button_visible: true,
        show_domain_as_title: true,
        native_bridge,
    }
}

// ---------------------------------------------------------- the native bridge
//
// roblox.com decides from the User-Agent whether it runs inside an app with a
// native bridge. The default identity says no, so a page that finishes a task
// has nobody to tell; windows that need to report get the identity that says yes.

/// The screen the engine reports (`APP_READY`) while asking for a sign-in
/// challenge, such as the two-step code. It arrives just before the `openWindow`,
/// so it says what the window is for without guessing from the address (#83).
pub const CHALLENGE_SCREEN: &str = "ChallengeHybridWebView";

/// Whether a window the engine opens on `url` while `screen` is up must run with the
/// native bridge.
///
/// The screen alone misses a check that is not part of a sign-in: one that Roblox
/// asks for when joining a game opens under `RootSwitchNavigator`, the signed-in
/// app's own screen, and only its address says what it is (ADR-063).
pub fn needs_native_bridge(screen: Option<&str>, url: &str) -> bool {
    screen == Some(CHALLENGE_SCREEN)
        || (cordial_window::webview_policy::evaluate(url).privileged_bridge_allowed
            && cordial_window::webview_policy::loggable_path(url).starts_with("/challenge/"))
}

/// The User-Agent that makes roblox.com run its hybrid layer natively.
///
/// The desktop identity leaves `Roblox.Hybrid.Bridge.isNative` false, so a
/// finished sign-in challenge never reaches the engine (#83,
/// `docs/analysis/webview-surface.md` section 10). Both `ROBLOX Android App` and
/// `Hybrid()` are needed. The channel stays `Cordial`, not `GooglePlayStore`.
/// They follow `browser`, WebKitGTK's own User-Agent, as an app's words follow the
/// web view's in any app: the window once sent an engine name with no system and
/// no version, which describes no browser there is.
/// `None` when `engine_ua` has no readable version.
pub fn native_bridge_user_agent(engine_ua: &str, browser: &str) -> Option<String> {
    if engine_ua.contains("ROBLOX Android App") && engine_ua.contains("Hybrid()") {
        return Some(engine_ua.to_string());
    }
    let after = engine_ua.split("RobloxApp/").nth(1)?;
    let version: String = after.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let well_formed = !version.is_empty() && version.len() <= 32 && version.split('.').all(|part| !part.is_empty());
    well_formed.then(|| {
        format!(
            "{browser}  ROBLOX Android App {version} Tablet Hybrid()  \
             Cordial RobloxApp/{version} (GlobalDist; Cordial)"
        )
    })
}

// ---------------------------------------------------------- the security check
//
// For a sign-in security check the engine sends no `openWindow`, only the
// app-bridge notification `OPEN_CAPTCHA_VIEW`; dropping it stops sign-in (#83).
//
// The payload keys, page address and open, close, restore focus sequence come
// from mocktail's `roblox_web_view_bridge.cc` (Copyright 2026 komaruworld,
// Apache-2.0; see `NOTICE` and `third_party/mocktail-webview/`). **They are
// `INFERRED` for this client**: nothing in `docs/traces/` has the notification.

/// The app-bridge notification type the engine sends.
pub const OPEN_CAPTCHA_VIEW: &str = "OPEN_CAPTCHA_VIEW";

/// Roblox answers 404 to both of these, although its Android app still names them
/// (`docs/analysis/webview-surface.md` section 15). Kept, because there is no
/// other address to use: the window opens and says so.
const CAPTCHA_LOGIN_URL: &str = "https://www.roblox.com/captcha/app/login";
const CAPTCHA_SIGNUP_URL: &str = "https://www.roblox.com/captcha/app/signup";
const CAPTCHA_TITLE: &str = "Roblox verification";
/// `hybrid-return-token=1` is what makes the page report through the hybrid
/// bridge instead of navigating on its own.
const CAPTCHA_RETURN_QUERY: &str = "hybrid-return-token=1";
const MAX_CAPTCHA_PAYLOAD_BYTES: usize = 64 * 1024;
const MAX_CAPTCHA_CREDENTIAL_BYTES: usize = 4096;

/// Set while a security check is the window on screen, so its close is
/// reported as focus returning rather than as an `openWindow` window closing.
static CAPTCHA_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

const BROADCAST_EVENT_SYMBOL: &str = "Java_com_roblox_engine_jni_NativeGLInterface_nativeBroadcastEventWithNamespace";
const BROADCAST_EVENT_CLASS: &str = "com/roblox/engine/jni/NativeGLInterface";
static BROADCAST_EVENT_NATIVE: OnceLock<usize> = OnceLock::new();

/// Percent-encode everything but RFC 3986 unreserved characters, which is what
/// `curl_easy_escape` does and so what the page was written against.
fn escape_query_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for &byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The page to show for an `OPEN_CAPTCHA_VIEW` payload. A `captchaType` of
/// `login` also needs `cvalueType` and `cvalue`; anything else is the sign-up
/// check. Error text never contains the payload: `cvalue` is a person's username,
/// email or phone number.
pub fn captcha_url(payload: &str) -> Result<String, String> {
    if payload.is_empty() || payload.len() > MAX_CAPTCHA_PAYLOAD_BYTES {
        return Err("the payload is empty or too large".into());
    }
    let value: serde_json::Value = serde_json::from_str(payload).map_err(|_| "the payload is not JSON".to_string())?;
    let object = value.as_object().ok_or("the payload is not a JSON object")?;
    let captcha_type = object.get("captchaType").and_then(|v| v.as_str()).ok_or("the payload has no captchaType")?;
    if captcha_type != "login" {
        return Ok(format!("{CAPTCHA_SIGNUP_URL}?{CAPTCHA_RETURN_QUERY}"));
    }
    let credential_type = match object.get("cvalueType").and_then(|v| v.as_str()) {
        Some("username") => "username",
        Some("email") => "email",
        Some("phone_number") => "phonenumber",
        Some(_) => return Err("the login check's credential type is not one Cordial knows".into()),
        None => return Err("the login check has no credential type".into()),
    };
    let credential = object.get("cvalue").and_then(|v| v.as_str()).ok_or("the login check has no credential value")?;
    if credential.is_empty()
        || credential.len() > MAX_CAPTCHA_CREDENTIAL_BYTES
        || credential.bytes().any(|b| b < 0x20 || b == 0x7f)
    {
        return Err("the login check's credential value is not usable".into());
    }
    Ok(format!(
        "{CAPTCHA_LOGIN_URL}?credentialsType={credential_type}&credentialsValue={}&{CAPTCHA_RETURN_QUERY}",
        escape_query_value(credential)
    ))
}

/// What [`dispatch_app_bridge`] did with a notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppBridgeOutcome {
    /// Not a notification this module acts on.
    Ignored,
    /// A request was handed to the presenter.
    Presented,
    /// The payload could not be turned into a page; nothing was opened.
    Refused(String),
}

/// Turn an app-bridge notification into a window, if it is one that wants one.
/// `present` is passed in so this can be tested without [`PRESENTER`].
pub fn dispatch_app_bridge(kind: &str, data: &str, present: impl FnOnce(OpenWindowRequest)) -> AppBridgeOutcome {
    if kind != OPEN_CAPTCHA_VIEW {
        return AppBridgeOutcome::Ignored;
    }
    match captcha_url(data) {
        Ok(url) => {
            present(OpenWindowRequest {
                url,
                title: Some(CAPTCHA_TITLE.to_string()),
                hide_header: false,
                back_button_visible: false,
                show_domain_as_title: false,
                // The check's whole job is to tell the app it was passed.
                native_bridge: true,
            });
            AppBridgeOutcome::Presented
        }
        Err(reason) => AppBridgeOutcome::Refused(reason),
    }
}

/// The sink the C side calls, on the engine's thread, for `OPEN_CAPTCHA_VIEW`.
/// Neither payload nor address is printed: the payload names the account.
extern "C" fn on_app_bridge(kind: *const c_char, data: *const c_char) {
    // SAFETY: the C side passes NUL-terminated strings that outlive the call.
    let (Some(kind), Some(data)) =
        (unsafe { crate::ffi_util::borrow_request(kind) }, unsafe { crate::ffi_util::borrow_request(data) })
    else {
        tracing::warn!(target: "webview", "an app-bridge notification arrived with a null field");
        return;
    };
    let (Ok(kind), Ok(data)) = (kind.to_str(), data.to_str()) else {
        tracing::warn!(target: "webview", "an app-bridge notification was not valid UTF-8");
        return;
    };
    let outcome = dispatch_app_bridge(kind, data, |request| match PRESENTER.get() {
        Some(present) => {
            CAPTCHA_OPEN.store(true, Ordering::Release);
            tracing::info!(target: "webview", "OPEN_CAPTCHA_VIEW: opening the security check");
            present(request);
        }
        None => tracing::warn!(
            target: "webview",
            "OPEN_CAPTCHA_VIEW arrived, but no presenter is installed; the security \
             check cannot be shown"
        ),
    });
    if let AppBridgeOutcome::Refused(reason) = outcome {
        tracing::warn!(target: "webview", "OPEN_CAPTCHA_VIEW could not be opened: {reason}");
    }
}

/// Start delivering `OPEN_CAPTCHA_VIEW` to [`on_app_bridge`], once the presenter
/// is installed. The class hook that reports it is registered regardless, so
/// without this the request is still logged as unheard.
pub fn install_app_bridge_sink() {
    cordial_linker_sys::game_activity::app_bridge_set_sink(Some(on_app_bridge));
}

/// Development trigger behind `CORDIAL_WEBVIEW_TEST_CAPTCHA=signup`, through the
/// real C++ hook and sink. Only sign-up: a sign-in check needs credentials, which
/// nothing here should ever fabricate or type.
pub fn dev_trigger_captcha(kind: &str) {
    if kind != "signup" {
        tracing::warn!(target: "webview", "CORDIAL_WEBVIEW_TEST_CAPTCHA={kind:?} is not a check this trigger sends (only `signup`)");
        return;
    }
    cordial_linker_sys::game_activity::app_bridge_test_fire(OPEN_CAPTCHA_VIEW, r#"{"captchaType":"signup"}"#);
}

/// Tell the engine app focus is back, after a security check closed. `INFERRED`,
/// as the section above: the call and its arguments are mocktail's.
fn return_focus_to_engine() {
    let Some(native) = BROADCAST_EVENT_NATIVE.get() else {
        tracing::warn!(
            target: "webview",
            "the security check closed, but {BROADCAST_EVENT_SYMBOL} was never \
             resolved; the engine will not be told focus is back"
        );
        return;
    };
    let f = *native as *mut c_void;
    // SAFETY: resolved under its own symbol name in `arm` and used for nothing
    // else; `call_static_strings` owns the buffers it passes for the call.
    match unsafe {
        cordial_linker_sys::game_activity::call_static_strings(f, BROADCAST_EVENT_CLASS, &["AppInput", "", "Focused"])
    } {
        Ok(()) => tracing::debug!(target: "webview", "the security check closed; the engine was told focus is back"),
        Err(e) => tracing::warn!(target: "webview", "telling the engine focus is back failed: {e}"),
    }
}

static KEYS: OnceLock<OpenWindowKeys> = OnceLock::new();

static CONNECTION: AtomicI64 = AtomicI64::new(0);
static IS_CONNECTED_NATIVE: OnceLock<usize> = OnceLock::new();

/// The close report's bus id and `MessageBus.publishRaw`, filled by [`arm`] and
/// used by [`report_window_closed`].
static CLOSE_BUS_ID: OnceLock<String> = OnceLock::new();
static PUBLISH_RAW_NATIVE: OnceLock<usize> = OnceLock::new();

/// The resolved `WebViewProtocol.signalJavascriptCallback` native, filled by
/// [`arm`]. See [`forward_bridge_message`] for what calling it does and does
/// not establish.
static SIGNAL_JAVASCRIPT_CALLBACK_NATIVE: OnceLock<usize> = OnceLock::new();

/// The sink for the engine publishing `openWindow`, on whichever thread it
/// published from. No GTK object may be touched here, so the parsed request goes
/// to the presenter.
///
/// **The URL itself is never printed**, only what
/// `cordial_window::webview_policy::evaluate` says about it: a Roblox web-view
/// URL can carry a one-time authentication ticket
/// (`docs/analysis/webview-surface.md` section 4).
extern "C" fn on_open_window(json: *const c_char) {
    // SAFETY: the C side passes a NUL-terminated string that outlives the
    // call, which is exactly `borrow_request`'s contract.
    let Some(request) = (unsafe { crate::ffi_util::borrow_request(json) }) else {
        tracing::warn!(target: "webview", "openWindow published with a null payload");
        return;
    };
    let bytes = request.to_bytes();
    let Ok(json) = std::str::from_utf8(bytes) else {
        tracing::warn!(target: "webview", "openWindow message arrived: {} bytes, not valid UTF-8", bytes.len());
        return;
    };
    let Some(keys) = KEYS.get() else {
        tracing::warn!(
            target: "webview",
            "openWindow message arrived: {} bytes, but this build's key vocabulary was \
             never read (arm() must run first, and must find getUrlKey and friends)",
            bytes.len()
        );
        return;
    };
    match parse_open_window(json, keys) {
        Ok(request) => {
            // The engine's own window takes over: whatever closes next is
            // answered on the message bus, not as a security check.
            CAPTCHA_OPEN.store(false, Ordering::Release);
            let mut request = request;
            let screen = cordial_linker_sys::game_activity::last_app_ready();
            request.native_bridge = needs_native_bridge(screen.as_deref(), &request.url);
            let verdict = cordial_window::webview_policy::evaluate(&request.url);
            tracing::info!(
                target: "webview",
                "openWindow message arrived: {} bytes, host {} (scheme {}), path {}, \
                 privileged {}, hideHeader {}, backButtonVisible {}, showDomainAsTitle {}, \
                 engine screen {}, native bridge {}",
                bytes.len(),
                verdict.host,
                verdict.scheme,
                cordial_window::webview_policy::loggable_path(&request.url),
                verdict.privileged_bridge_allowed,
                request.hide_header,
                request.back_button_visible,
                request.show_domain_as_title,
                screen.as_deref().unwrap_or("(none yet)"),
                request.native_bridge,
            );
            match PRESENTER.get() {
                Some(present) => present(request),
                // Only between `arm` and `set_presenter` in the loader.
                None => tracing::warn!(
                    target: "webview",
                    "openWindow arrived before a presenter was installed; the window is dropped"
                ),
            }
        }
        Err(reason) => {
            tracing::warn!(target: "webview", "openWindow message arrived: {} bytes, but could not be parsed: {reason}", bytes.len());
        }
    }
}

/// The protocol's direct natives, each resolved on its own so that one missing
/// export costs only what needs it.
fn resolve_direct_natives(symbol: &mut impl FnMut(&str) -> Option<*mut c_void>) {
    // A lifecycle call, so made first. Whether it is required is not
    // established: `openWindow` subscribes and fires without it.
    match symbol("Java_com_roblox_protocols_webview_WebViewProtocol_initializeAndroidWebViewProtocol") {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        Some(f) => match unsafe { cordial_linker_sys::game_activity::protocol_init(f, CLASS) } {
            Ok(()) => tracing::debug!(target: "webview", "initializeAndroidWebViewProtocol ok"),
            Err(e) => tracing::warn!(target: "webview", "initializeAndroidWebViewProtocol failed: {e}"),
        },
        None => tracing::warn!(
            target: "webview",
            "initializeAndroidWebViewProtocol is not exported by this build"
        ),
    }

    // Stored for [`forward_bridge_message`].
    match symbol("Java_com_roblox_protocols_webview_WebViewProtocol_signalJavascriptCallback") {
        Some(f) => {
            let _ = SIGNAL_JAVASCRIPT_CALLBACK_NATIVE.set(f as usize);
            tracing::debug!(target: "webview", "signalJavascriptCallback resolved; bridge messages can be forwarded");
        }
        None => tracing::warn!(
            target: "webview",
            "signalJavascriptCallback is not exported by this build; bridge messages \
             will not be forwarded to the engine"
        ),
    }

    // `nativeBroadcastEventWithNamespace`, which a closed security check uses
    // to hand app focus back to the engine -- see [`report_window_closed`].
    match symbol(BROADCAST_EVENT_SYMBOL) {
        Some(f) => {
            let _ = BROADCAST_EVENT_NATIVE.set(f as usize);
        }
        None => tracing::warn!(
            target: "webview",
            "{BROADCAST_EVENT_SYMBOL} is not exported by this build; a closed \
             security check will not hand focus back to the engine"
        ),
    }
}

/// The bus id for `protocol`.`method`, composed by the engine.
///
/// # Safety
/// `get_message_id` is `MessageBus.getMessageId` from the loaded libroblox.so.
unsafe fn message_id(get_message_id: *mut c_void, protocol: &str, method: &str) -> Result<String, String> {
    // SAFETY: `get_message_id` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    unsafe {
        cordial_linker_sys::game_activity::call_static_two_strings_ret_string(get_message_id, BUS, protocol, method)
    }
}

/// `MessageBus.doSubscribeRaw` on `id`, with `sink` receiving each message.
///
/// # Safety
/// `do_subscribe_raw` is that native, resolved under its own name.
unsafe fn subscribe(
    do_subscribe_raw: *mut c_void,
    id: &CStr,
    sink: extern "C" fn(*const c_char),
) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `do_subscribe_raw` resolved under its own name, so it is the
    // native `cordial_messagebus_subscribe` expects; every buffer outlives
    // the call.
    let rc = unsafe {
        cordial_messagebus_subscribe(
            do_subscribe_raw,
            id.as_ptr(),
            Some(sink),
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc != 0 {
        return Err(take_err(err));
    }
    Ok(())
}

/// Subscribe to `openWindow`. Returns `doSubscribeRaw` once the subscription
/// was accepted, for the other subscription to use.
fn subscribe_open_window(
    symbol: &mut impl FnMut(&str) -> Option<*mut c_void>,
    get_message_id: *mut c_void,
    protocol: &str,
    open_window_id: &str,
) -> Option<*mut c_void> {
    // SAFETY: `get_message_id` is the native resolved under that name.
    let bus_id = match unsafe { message_id(get_message_id, protocol, open_window_id) } {
        Ok(id) => id,
        Err(e) => {
            tracing::warn!(target: "webview", "getMessageId({protocol:?}, {open_window_id:?}) failed: {e}");
            return None;
        }
    };

    let Some(do_subscribe_raw) = symbol("Java_com_roblox_universalapp_messagebus_MessageBus_doSubscribeRaw") else {
        tracing::warn!(
            target: "webview",
            "MessageBus.doSubscribeRaw is not exported; openWindow will do nothing"
        );
        return None;
    };
    let Ok(id) = CString::new(bus_id.clone()) else {
        tracing::warn!(target: "webview", "the bus id getMessageId returned has a NUL in it: {bus_id:?}");
        return None;
    };
    // SAFETY: `do_subscribe_raw` resolved under its own name just above.
    if let Err(e) = unsafe { subscribe(do_subscribe_raw, &id, on_open_window) } {
        tracing::warn!(target: "webview", "doSubscribeRaw failed: {e}");
        return None;
    }
    // SAFETY: reads a value the subscribe call above stored, keyed by the
    // same message id.
    let ptr = unsafe { cordial_messagebus_connection_ptr(id.as_ptr()) };
    CONNECTION.store(ptr, Ordering::Relaxed);
    if let Some(f) = symbol("Java_com_roblox_universalapp_messagebus_Connection_isConnected") {
        let _ = IS_CONNECTED_NATIVE.set(f as usize);
    }
    match connected() {
        Some(true) => tracing::debug!(
            target: "webview",
            "subscribed to {bus_id} ({protocol}.{open_window_id}); the bus says it \
             is live"
        ),
        Some(false) => tracing::warn!(
            target: "webview",
            "subscribed to {bus_id}, but the bus says the connection is not live"
        ),
        None => tracing::debug!(
            target: "webview",
            "subscribed to {bus_id}; nothing here can confirm it (no Connection came \
             back)"
        ),
    }
    Some(do_subscribe_raw)
}

fn subscribe_close_window(
    get_message_id: *mut c_void,
    do_subscribe_raw: *mut c_void,
    protocol: &str,
    close_window_id: &str,
) {
    // Best-effort: a build where this fails still has a working `openWindow`.
    // SAFETY: `get_message_id` is the native resolved under that name.
    let close_window_bus_id = match unsafe { message_id(get_message_id, protocol, close_window_id) } {
        Ok(id) => id,
        Err(e) => {
            tracing::warn!(
                target: "webview",
                "getMessageId({protocol:?}, {close_window_id:?}) failed: {e}"
            );
            return;
        }
    };
    let Ok(id) = CString::new(close_window_bus_id.clone()) else {
        tracing::warn!(
            target: "webview",
            "the close-window bus id getMessageId returned has a NUL in \
             it: {close_window_bus_id:?}"
        );
        return;
    };
    // SAFETY: `do_subscribe_raw` resolved under its own name, and used the same way as the `openWindow` subscription.
    match unsafe { subscribe(do_subscribe_raw, &id, on_close_window) } {
        Ok(()) => tracing::debug!(
            target: "webview",
            "subscribed to {close_window_bus_id} \
             ({protocol}.{close_window_id}); a closeWindow message will now \
             close the open window"
        ),
        Err(e) => tracing::warn!(
            target: "webview",
            "subscribing to {close_window_bus_id} failed: {e}"
        ),
    }
}

/// Cache what [`report_window_closed`] publishes with.
fn arm_close_report(
    symbol: &mut impl FnMut(&str) -> Option<*mut c_void>,
    get_message_id: *mut c_void,
    protocol: &str,
    handle_close_id: Option<String>,
) {
    // **Using `getHandleWindowCloseId` is `INFERRED`**: the dex does not label
    // its direction against `getCloseWindowId`'s. The open, close and mutate ids
    // group as engine-to-host commands and "handle" names what consumes a report
    // (`docs/analysis/webview-surface.md` section 3c). A canvas still blank after
    // publishing means this reading is wrong.
    let Some(handle_close_id) = handle_close_id else {
        tracing::warn!(
            target: "webview",
            "no getHandleWindowCloseId in this build's vocabulary; a closed window \
             will not be reported to the engine"
        );
        return;
    };
    // SAFETY: `get_message_id` is the native resolved under that name.
    let close_bus_id = match unsafe { message_id(get_message_id, protocol, &handle_close_id) } {
        Ok(id) => id,
        Err(e) => {
            tracing::warn!(target: "webview", "getMessageId({protocol:?}, {handle_close_id:?}) failed: {e}");
            return;
        }
    };
    let Some(publish_raw) = symbol("Java_com_roblox_universalapp_messagebus_MessageBus_publishRaw") else {
        tracing::warn!(
            target: "webview",
            "MessageBus.publishRaw is not exported; a closed window will not be \
             reported to the engine"
        );
        return;
    };
    if CLOSE_BUS_ID.set(close_bus_id.clone()).is_err() {
        tracing::debug!(target: "webview", "arm() called twice; keeping the first build's close-report bus id");
    }
    let _ = PUBLISH_RAW_NATIVE.set(publish_raw as usize);
    tracing::debug!(
        target: "webview",
        "armed to report a closed window on {close_bus_id} ({protocol}.{handle_close_id})"
    );
}

/// Subscribe to the engine's `openWindow` message, and resolve what
/// [`report_window_closed`] needs.
///
/// The bus id comes from `getMessageId` rather than a constant that changes
/// between builds. Call this once the AGDK handle exists and the app bridge has
/// started, since the bus must exist before anything can subscribe.
pub fn arm(mut symbol: impl FnMut(&str) -> Option<*mut c_void>) {
    resolve_direct_natives(&mut symbol);

    let vocabulary = read_vocabulary(&mut symbol);
    match OpenWindowKeys::from_vocabulary(&vocabulary) {
        Ok(keys) => {
            if KEYS.set(keys).is_err() {
                tracing::debug!(target: "webview", "arm() called twice; keeping the first build's key vocabulary");
            }
        }
        Err(missing) => tracing::warn!(
            target: "webview",
            "{} of openWindow's key getters gave no name ({}), so a message will \
             arrive and cannot be parsed",
            missing.len(),
            missing.join(", ")
        ),
    }
    let get = |label: &str| vocabulary.entries.iter().find(|(l, _)| *l == label).map(|(_, v)| v.clone());
    let (Some(protocol), Some(open_window_id)) = (get("protocol"), get("open-window")) else {
        tracing::warn!(
            target: "webview",
            "cannot subscribe to openWindow without getProtocolName and \
             getOpenWindowId (see the vocabulary reported above)"
        );
        return;
    };
    let Some(get_message_id) = symbol("Java_com_roblox_universalapp_messagebus_MessageBus_getMessageId") else {
        tracing::warn!(target: "webview", "MessageBus.getMessageId is not exported; not subscribing");
        return;
    };

    let Some(do_subscribe_raw) = subscribe_open_window(&mut symbol, get_message_id, &protocol, &open_window_id) else {
        return;
    };

    match get("close-window") {
        Some(close_window_id) => subscribe_close_window(get_message_id, do_subscribe_raw, &protocol, &close_window_id),
        None => tracing::warn!(
            target: "webview",
            "no getCloseWindowId in this build's vocabulary; a closeWindow message \
             cannot be subscribed to"
        ),
    }

    arm_close_report(&mut symbol, get_message_id, &protocol, get("handle-window-close"));
}

/// Tell the engine a web window closed.
///
/// The engine blanks its own drawing when a window opens, expecting to be
/// covered, so without this publish the canvas stays blank. The payload is `{}`:
/// the protocol has no window identifier and there is only ever one window.
///
/// Warns loudly if [`arm`] never got this far, since silence would read as "the
/// report was sent".
pub fn report_window_closed() {
    // A security check was not opened by the engine's `openWindow`, so the
    // engine is not waiting for `handleWindowClose` -- it is told app focus is
    // back, which is what mocktail does for the same window.
    if CAPTCHA_OPEN.swap(false, Ordering::AcqRel) {
        return_focus_to_engine();
        return;
    }
    let (Some(bus_id), Some(publish_raw)) = (CLOSE_BUS_ID.get(), PUBLISH_RAW_NATIVE.get()) else {
        tracing::warn!(
            target: "webview",
            "a window closed, but this build never armed a handle-window-close report \
             (see arm()'s log above); the engine will not be told"
        );
        return;
    };
    let f = *publish_raw as *mut c_void;
    // SAFETY: `publish_raw` was resolved under its own symbol name in `arm`
    // and never used for anything else; `call_static_strings` owns its own
    // buffers for the call.
    match unsafe { cordial_linker_sys::game_activity::call_static_strings(f, BUS, &[bus_id.as_str(), "{}"]) } {
        Ok(()) => tracing::debug!(target: "webview", "reported window closed on {bus_id}"),
        Err(e) => tracing::warn!(target: "webview", "reporting window closed on {bus_id} failed: {e}"),
    }
}

/// The runtime half of the fix for issues #40 and #34, on unless
/// `CORDIAL_WEBVIEW_DISABLE_HYBRID_LAUNCH` is set. The shell's injected script
/// posts `Roblox.Hybrid.Game.launchGame` through `executeRoblox` and this side
/// recognises it. The variable is the shell's own, so one setting turns off both
/// halves (see `hybrid_launch_enabled` in `cordial_window::webview`).
pub fn hybrid_launch_enabled() -> bool {
    std::env::var_os("CORDIAL_WEBVIEW_DISABLE_HYBRID_LAUNCH").is_none()
}

/// Claims a `Roblox.Hybrid.Game.launchGame` interception inside an ordinary
/// `executeRoblox` message, by its `requestType` (issue #40). A claimed message
/// must not also go to `signalJavascriptCallback`, which expects a different
/// envelope. A field present but not a JSON string is treated as absent.
///
/// **Also closes the web window, but only once the publish succeeds**: the engine
/// publishes no `closeWindow` for a join
/// (`docs/analysis/webview-surface.md` section 13), and closing over a failed
/// publish would strand the player on a blank canvas.
fn route_as_hybrid_launch(message: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(message) else {
        return false;
    };
    let Some(object) = value.as_object() else {
        return false;
    };
    // `RequestGameJob` is a specific public server; a private server's Join
    // sends `RequestPrivateGame` with its codes. The names match mocktail's
    // `roblox_launch_uri.cc`.
    if !matches!(
        object.get("requestType").and_then(|v| v.as_str()),
        Some("RequestGameJob" | "RequestPrivateGame" | "RequestGame")
    ) {
        return false;
    }
    let str_field = |k: &str| object.get(k).and_then(|v| v.as_str());
    let Some(place_id) = str_field("placeId") else {
        tracing::warn!(
            target: "webview",
            "hybrid launch payload has no string placeId; not publishing anything"
        );
        return true;
    };
    match crate::deeplink::publish_hybrid_game_launch(&crate::deeplink::HybridLaunch {
        place_id,
        instance_id: str_field("instanceId"),
        join_attempt_id: str_field("joinAttemptId"),
        join_attempt_origin: str_field("joinAttemptOrigin"),
        browser_tracker_id: str_field("browserTrackerId"),
        access_code: str_field("accessCode"),
        link_code: str_field("linkCode"),
        reserved_server_access_code: str_field("reservedServerAccessCode"),
    }) {
        Ok(()) => {
            tracing::info!(target: "webview", "hybrid launch: handed off to deeplink::publish_hybrid_game_launch");
            // The join is on the bus, so close as `close-window` would have:
            // `handleWindowClose` is still reported and the canvas raised.
            match CLOSE_HANDLER.get() {
                Some(close) => close(),
                None => tracing::warn!(
                    target: "webview",
                    "no close handler installed; the web window will stay open over \
                     the game that just started"
                ),
            }
        }
        Err(e) => tracing::warn!(target: "webview", "hybrid launch: could not publish: {e}"),
    }
    true
}

/// Hand an approved bridge message to `WebViewProtocol.signalJavascriptCallback`.
///
/// Every message has already passed `cordial_window::webview::open`'s policy.
/// With nothing answering, the page falls back to ordinary navigation, so Join
/// opens the game's detail page. **A successful call here is not evidence that
/// Join worked.**
///
/// The native is static in Roblox 2.749.0.1427's dex, which is how
/// [`cordial_linker_sys::game_activity::call_static_strings`] calls it.
///
/// **The message itself is never logged**, only its length, unless
/// `CORDIAL_LOG=bridge=trace` is set: it can carry a one-time authentication
/// ticket (`docs/analysis/webview-surface.md` section 4).
pub fn forward_bridge_message(message: &str) {
    // Trace only, so off by default: a bridge command can carry a
    // private-server `accessCode` (#40 is why it can be seen at all).
    tracing::trace!(target: "bridge", "bridge message: {message}");
    if hybrid_launch_enabled() && route_as_hybrid_launch(message) {
        return;
    }
    let Some(native) = SIGNAL_JAVASCRIPT_CALLBACK_NATIVE.get() else {
        // Loud: the page believes its command was delivered.
        tracing::warn!(
            target: "webview",
            "a bridge message passed policy ({} bytes), but this build never resolved \
             signalJavascriptCallback (see arm()'s log above); the engine will not receive it",
            message.len()
        );
        return;
    };
    let f = *native as *mut c_void;
    // SAFETY: `native` was resolved under its own symbol name in `arm` and is
    // never used for anything else; `call_static_strings` owns the buffers it
    // passes for the duration of the call.
    match unsafe { cordial_linker_sys::game_activity::call_static_strings(f, CLASS, &[message]) } {
        Ok(()) => tracing::debug!(
            target: "webview",
            "forwarded a bridge message to signalJavascriptCallback ({} bytes); \
             whether the engine acted on it is not established by this line",
            message.len()
        ),
        Err(e) => tracing::warn!(target: "webview", "forwarding a bridge message failed: {e}"),
    }
}

/// What `Connection.isConnected` says about the subscription, or `None` when
/// there is nothing to ask about. Mirrors `android::clipboard::connected`.
pub fn connected() -> Option<bool> {
    let ptr = CONNECTION.load(Ordering::Relaxed);
    let f = *IS_CONNECTED_NATIVE.get()? as *mut c_void;
    if ptr == 0 {
        return None;
    }
    let mut out: c_int = -1;
    let mut err = vec![0u8; 256];
    // SAFETY: the native resolved under its own name; the buffers outlive the call.
    let rc = unsafe {
        cordial_messagebus_is_connected(f, ptr, &mut out as *mut c_int, err.as_mut_ptr() as *mut c_char, err.len())
    };
    (rc == 0).then_some(out != 0)
}

/// Convert a parsed request into what `cordial_window::webview::open` takes. The
/// presenter passes the cookie in, since it chooses the thread that may block on
/// the Secret Service.
#[cfg(feature = "webview")]
pub fn to_shell_request(
    request: &OpenWindowRequest,
    (roblox_session_cookie, device_cookies): (Option<String>, Vec<(&'static str, String, bool)>),
    theme: &'static str,
) -> cordial_window::webview::WindowRequest {
    cordial_window::webview::WindowRequest {
        url: request.url.clone(),
        title: request.title.clone(),
        hide_header: request.hide_header,
        show_domain_as_title: request.show_domain_as_title,
        back_button_visible: request.back_button_visible,
        roblox_session_cookie,
        device_cookies,
        theme: Some(theme),
        // The same identity `setWebviewUserAgent` gives the engine, except that
        // a window needing the native bridge gets the Android hybrid shape.
        // `None` leaves WebKitGTK's default rather than a fabricated string.
        user_agent: window_user_agent(
            request.native_bridge,
            user_agent(),
            &cordial_window::webview::browser_user_agent(),
        ),
    }
}

/// The theme a web window should use, from the text of Roblox's own
/// `appStorage.json`: the Mode chosen on this device for the signed-in account,
/// else the account's theme, else whatever the desktop uses.
///
/// Derived from mocktail's `ReadRobloxThemeCache`
/// (`src/runtime/platform_cache_migration.cc`), Copyright 2026 komaruworld,
/// Apache-2.0. It does not know the `system` pair, which is what Mode "System"
/// saves.
pub fn page_theme(app_storage: &str) -> &'static str {
    use serde_json::Value;
    let saved: Value = serde_json::from_str(app_storage).unwrap_or_default();
    let modes: Value =
        saved["DeviceLevelTheme"].as_str().and_then(|m| serde_json::from_str(m).ok()).unwrap_or_default();
    let mode = saved["UserId"].as_str().and_then(|id| modes[id].as_str());
    match mode.or(saved["AuthenticatedTheme"].as_str()) {
        Some("dark" | "systemDark") => "dark",
        Some("light" | "systemLight") => "light",
        _ => "system",
    }
}

/// The User-Agent one window is opened with, where `browser` is WebKitGTK's own.
/// Split from [`to_shell_request`] so the choice can be tested without a native
/// shim to ask.
pub fn window_user_agent(native_bridge: bool, engine_ua: Option<String>, browser: &str) -> Option<String> {
    if !native_bridge {
        // The `roblox-app` identity's is a bare app token, and a site that looks for
        // a browser takes that for a crawler: the developer forum answers with its
        // text-only page.
        return engine_ua.map(|ua| if ua.starts_with("Mozilla/") { ua } else { format!("{browser} {ua}") });
    }
    match engine_ua.as_deref().and_then(|ua| native_bridge_user_agent(ua, browser)) {
        Some(ua) => {
            tracing::debug!(target: "webview", "this window runs with the app's native bridge (Android hybrid User-Agent)");
            Some(ua)
        }
        None => {
            tracing::warn!(
                target: "webview",
                "this window needs the app's native bridge, but the engine's \
                 User-Agent has no version to build one from; it keeps the engine's own"
            );
            engine_ua
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The symbol names are built by concatenation, and a typo in the prefix
    /// would make every lookup miss at once and read as "the build does not
    /// export this" rather than as a bug here.
    #[test]
    fn getter_symbols_are_spelled_the_way_the_engine_exports_them() {
        let mut asked = Vec::new();
        let _ = read_vocabulary(|name| {
            asked.push(name.to_string());
            None
        });
        assert_eq!(asked.len(), STRING_GETTERS.len());
        assert!(asked.contains(&"Java_com_roblox_protocols_webview_WebViewProtocol_getUrlKey".to_string()));
        assert!(asked.contains(&"Java_com_roblox_protocols_webview_WebViewProtocol_getOpenWindowId".to_string()));
        assert!(asked.iter().all(|n| n.starts_with("Java_com_roblox_protocols_webview_WebViewProtocol_")));
    }

    /// "Absent" and "answered with an empty string" need different work, so they
    /// must not look alike.
    #[test]
    fn a_missing_getter_is_recorded_rather_than_silently_skipped() {
        let v = read_vocabulary(|_| None);
        assert!(v.entries.is_empty());
        assert_eq!(v.missing.len(), STRING_GETTERS.len());
    }

    /// Same spelling discipline as the vocabulary getters: a typo in either
    /// symbol name would read as "this build does not export MessageBus" and
    /// send the next agent looking at the wrong build rather than at this file.
    #[test]
    fn bus_native_symbols_are_spelled_the_way_the_engine_exports_them() {
        let mut asked = Vec::new();
        let _ = find_bus_natives(|name| {
            asked.push(name.to_string());
            None
        });
        assert_eq!(asked.len(), 2);
        assert!(asked.contains(&"Java_com_roblox_universalapp_messagebus_MessageBus_getMessageId".to_string()));
        assert!(asked.contains(&"Java_com_roblox_universalapp_messagebus_MessageBus_doSubscribeRaw".to_string()));
    }

    /// Neither native being found must read as neither found, not as a partial
    /// or default-true answer that would let `report_bus_natives` claim
    /// something it never checked.
    #[test]
    fn missing_bus_natives_are_reported_as_missing() {
        let n = find_bus_natives(|_| None);
        assert!(!n.get_message_id);
        assert!(!n.do_subscribe_raw);
    }

    /// A build with none of this protocol must not crash trying to subscribe.
    /// This is as far as `arm` can be tested: past here it calls function
    /// pointers that need a real JNI environment.
    #[test]
    fn arm_does_nothing_when_the_vocabulary_is_not_exported() {
        arm(|_| None);
        assert!(connected().is_none(), "a bare arm() with nothing exported must not connect");
    }

    /// A stand-in vocabulary. **Not a claim about any real build's keys**, which
    /// are unobserved (`docs/analysis/webview-surface.md` section 6).
    fn stand_in_keys() -> OpenWindowKeys {
        OpenWindowKeys {
            url: "url".into(),
            title: "title".into(),
            hide_header: "hideHeader".into(),
            back_button_visible: "backButtonVisible".into(),
            show_domain_as_title: "showDomainAsTitle".into(),
        }
    }

    #[test]
    fn from_vocabulary_reads_every_key_by_its_label() {
        let v = Vocabulary {
            entries: vec![
                ("key:url", "u".into()),
                ("key:title", "t".into()),
                ("key:hide-header", "hh".into()),
                ("key:back-button-visible", "bbv".into()),
                ("key:show-domain-as-title", "sdat".into()),
            ],
            missing: Vec::new(),
        };
        let keys = OpenWindowKeys::from_vocabulary(&v).expect("all five present");
        assert_eq!(keys.url, "u");
        assert_eq!(keys.title, "t");
        assert_eq!(keys.hide_header, "hh");
        assert_eq!(keys.back_button_visible, "bbv");
        assert_eq!(keys.show_domain_as_title, "sdat");
    }

    /// Every missing getter must be named, not just the first — see the
    /// function's own doc for why a partial vocabulary is a different fact
    /// from a single hole in it.
    #[test]
    fn from_vocabulary_names_every_missing_getter() {
        let v = Vocabulary { entries: vec![("key:url", "u".into())], missing: Vec::new() };
        let missing = OpenWindowKeys::from_vocabulary(&v).unwrap_err();
        assert_eq!(missing.len(), 4);
        assert!(!missing.contains(&"key:url"));
        assert!(missing.contains(&"key:title"));
    }

    /// Constructed, **not captured**: no real `openWindow` payload is on record
    /// beyond its size, about 90 bytes.
    #[test]
    fn a_constructed_open_window_payload_parses() {
        let json = r#"{"url":"https://www.roblox.com/games/mock","hideHeader":false}"#;
        // Recorded rather than asserted to a specific figure: the point is
        // that this is the same order of magnitude as the one real capture
        // ("90 bytes"), not that it reproduces it.
        assert!(json.len() > 40 && json.len() < 200, "payload should be a small JSON object, was {} bytes", json.len());
        let request = parse_open_window(json, &stand_in_keys()).expect("a well-formed payload parses");
        assert_eq!(request.url, "https://www.roblox.com/games/mock");
        assert!(!request.hide_header);
        assert!(!request.back_button_visible, "absent fields default to false");
        assert!(request.title.is_none());
    }

    #[test]
    fn a_payload_with_no_url_is_refused() {
        let err = parse_open_window(r#"{"title":"Marketplace"}"#, &stand_in_keys()).unwrap_err();
        assert!(err.contains("url"), "{err}");
    }

    #[test]
    fn an_empty_url_is_refused_the_same_as_a_missing_one() {
        let err = parse_open_window(r#"{"url":""}"#, &stand_in_keys()).unwrap_err();
        assert!(err.contains("url"), "{err}");
    }

    #[test]
    fn malformed_json_is_refused_rather_than_panicking() {
        assert!(parse_open_window("not json", &stand_in_keys()).is_err());
        assert!(parse_open_window("[]", &stand_in_keys()).is_err(), "an array is not an object");
    }

    #[test]
    fn a_valid_roblosecurity_pair_is_extracted() {
        let jar = ".ROBLOSECURITY=abc123-value; other=1";
        assert_eq!(extract_roblosecurity(jar).unwrap(), "abc123-value");
    }

    #[test]
    fn a_jar_with_no_roblosecurity_pair_is_refused() {
        assert!(extract_roblosecurity("other=1; another=2").is_err());
    }

    #[test]
    fn an_empty_roblosecurity_value_is_refused() {
        assert_eq!(
            extract_roblosecurity(".ROBLOSECURITY=; other=1").unwrap_err(),
            ".ROBLOSECURITY is present but empty"
        );
    }

    /// The header-injection shape: a control byte or a semicolon-adjacent
    /// character smuggled into the value would land inside a `Set-Cookie`
    /// header WebKit sends verbatim.
    #[test]
    fn a_roblosecurity_value_with_an_unsafe_byte_is_refused() {
        assert!(extract_roblosecurity(".ROBLOSECURITY=abc\ndef").is_err());
        assert!(extract_roblosecurity(".ROBLOSECURITY=abc\"def").is_err());
    }

    #[test]
    fn an_oversized_roblosecurity_value_is_refused() {
        let huge = "a".repeat(MAX_ROBLOSECURITY_COOKIE_BYTES + 1);
        assert!(extract_roblosecurity(&format!(".ROBLOSECURITY={huge}")).is_err());
    }

    /// A signed-out jar as the store holds it, with stand-in values.
    #[test]
    fn the_device_cookies_are_taken_and_nothing_else_is() {
        let jar = "RBXEventTrackerV2=CreateDate=1/2/2026 3:04:05&browserid=7; GuestData=UserID=-5; \
                   RBXAppDeviceIdentifier=AppDeviceIdentifier=x; .ROBLOSECURITY=secret; other=1";
        assert_eq!(
            extract_device_cookies(jar),
            [
                ("RBXEventTrackerV2", "CreateDate=1/2/2026 3:04:05&browserid=7".to_string(), false),
                ("GuestData", "UserID=-5".to_string(), false),
                ("RBXAppDeviceIdentifier", "AppDeviceIdentifier=x".to_string(), true),
            ]
        );
    }

    #[test]
    fn a_device_cookie_that_is_missing_empty_or_unsafe_is_left_out() {
        assert!(extract_device_cookies("").is_empty());
        assert!(extract_device_cookies("GuestData=; RBXEventTrackerV2=a\nb; XGuestData=1").is_empty());
    }

    /// The only test that touches `PRESENTER`, so it needs no lock.
    #[test]
    fn set_presenter_keeps_the_first_installation() {
        use std::sync::atomic::{AtomicUsize, Ordering as O};
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        set_presenter(|_req| {
            CALLS.fetch_add(1, O::SeqCst);
        });
        // A second installation must not panic and must not replace the
        // first -- there is no second `CALLS` counter to prove it changed,
        // which is the point: nothing observable here should change.
        set_presenter(|_req| {
            CALLS.fetch_add(100, O::SeqCst);
        });
        if let Some(present) = PRESENTER.get() {
            present(OpenWindowRequest {
                url: "https://www.roblox.com/".into(),
                title: None,
                hide_header: false,
                back_button_visible: false,
                show_domain_as_title: false,
                native_bridge: false,
            });
        }
        assert_eq!(CALLS.load(O::SeqCst), 1, "the second presenter must never run");
    }

    /// Calls `on_close_window` directly: subscribing needs a real JNI
    /// environment.
    #[test]
    fn set_close_handler_keeps_the_first_installation() {
        use std::sync::atomic::{AtomicUsize, Ordering as O};
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        set_close_handler(|| {
            CALLS.fetch_add(1, O::SeqCst);
        });
        set_close_handler(|| {
            CALLS.fetch_add(100, O::SeqCst);
        });
        on_close_window(std::ptr::null());
        assert_eq!(CALLS.load(O::SeqCst), 1, "the second close handler must never run");
    }

    #[test]
    fn a_login_check_carries_the_credential_escaped() {
        let url = captcha_url(r#"{"captchaType":"login","cvalueType":"email","cvalue":"a b+c@example.com"}"#)
            .expect("a login payload");
        assert_eq!(
            url,
            "https://www.roblox.com/captcha/app/login?credentialsType=email\
             &credentialsValue=a%20b%2Bc%40example.com&hybrid-return-token=1"
        );
    }

    #[test]
    fn a_phone_number_is_named_phonenumber_in_the_address() {
        let url = captcha_url(r#"{"captchaType":"login","cvalueType":"phone_number","cvalue":"+15551234"}"#).unwrap();
        assert!(url.contains("credentialsType=phonenumber&credentialsValue=%2B15551234&"), "{url}");
    }

    #[test]
    fn any_other_captcha_type_is_the_sign_up_check() {
        assert_eq!(
            captcha_url(r#"{"captchaType":"signup"}"#).unwrap(),
            "https://www.roblox.com/captcha/app/signup?hybrid-return-token=1"
        );
    }

    #[test]
    fn a_bad_payload_is_refused_without_echoing_the_credential() {
        for payload in [
            "",
            "not json",
            "[]",
            r#"{}"#,
            r#"{"captchaType":"login"}"#,
            r#"{"captchaType":"login","cvalueType":"fax","cvalue":"secret-name"}"#,
            r#"{"captchaType":"login","cvalueType":"username"}"#,
            r#"{"captchaType":"login","cvalueType":"username","cvalue":""}"#,
            r#"{"captchaType":"login","cvalueType":"username","cvalue":"se\ncret-name"}"#,
        ] {
            let err = captcha_url(payload).expect_err(payload);
            assert!(!err.contains("secret-name"), "{err}");
        }
        let long = format!(
            r#"{{"captchaType":"login","cvalueType":"username","cvalue":"{}"}}"#,
            "x".repeat(MAX_CAPTCHA_CREDENTIAL_BYTES + 1)
        );
        assert!(captcha_url(&long).is_err());
    }

    #[test]
    fn open_captcha_view_is_presented_as_a_window_and_nothing_else_is() {
        let mut seen = None;
        let outcome = dispatch_app_bridge(
            OPEN_CAPTCHA_VIEW,
            r#"{"captchaType":"login","cvalueType":"username","cvalue":"someone"}"#,
            |request| seen = Some(request),
        );
        assert_eq!(outcome, AppBridgeOutcome::Presented);
        let request = seen.expect("the presenter was called");
        assert!(request.url.starts_with("https://www.roblox.com/captcha/app/login?"));
        assert_eq!(request.title.as_deref(), Some("Roblox verification"));
        assert!(!request.hide_header);
        assert!(request.native_bridge, "the check reports its result through the app's bridge");

        let mut called = false;
        for kind in ["APP_READY", "PURCHASE_ROBUX", ""] {
            assert_eq!(dispatch_app_bridge(kind, "{}", |_| called = true), AppBridgeOutcome::Ignored);
        }
        assert!(!called);
    }

    /// The User-Agent the second #83 reporter's client sent, from their log.
    const DESKTOP_UA: &str = "Mozilla/5.0 (31440MB; 1720x1350; 160x160; 1720x1350; Cordial) \
        AppleWebKit/537.36 (KHTML, like Gecko)  ROBLOX Windows App 2.738.1397 Desktop Hybrid()  \
        Cordial RobloxApp/2.738.1397 (GlobalDist; Cordial)";

    /// WebKitGTK 2.54.6's own, from a new `webkit6::Settings`.
    const BROWSER_UA: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15 (KHTML, like Gecko) \
        Version/60.5 Safari/605.1.15";

    /// Only a check must reach the app, whichever screen it opens under. Join works
    /// under the desktop identity (#40), so nothing else is changed.
    #[test]
    fn only_a_check_asks_for_the_native_bridge() {
        let check = "https://www.roblox.com/challenge/cdn/hybrid?challengeId=x";
        let game = "https://www.roblox.com/games/1/x?next=/challenge/cdn/hybrid";
        assert!(needs_native_bridge(Some("ChallengeHybridWebView"), game), "the screen says so");
        assert!(needs_native_bridge(Some("RootSwitchNavigator"), check), "asked for by a join");
        assert!(needs_native_bridge(None, check), "no screen reported yet");
        for other in ["Login", "Home", "Landing", "Startup", "RootSwitchNavigator", "", "challengehybridwebview"] {
            assert!(!needs_native_bridge(Some(other), game), "{other:?}");
        }
        for url in [
            "https://example.com/challenge/cdn/hybrid",
            "http://www.roblox.com/challenge/cdn/hybrid",
            "https://www.roblox.com/challenges",
            "https://www.roblox.com/my/account",
        ] {
            assert!(!needs_native_bridge(Some("RootSwitchNavigator"), url), "{url}");
        }
    }

    /// Measured on 2026-10-16 against roblox.com: this string and mocktail's
    /// make `Roblox.Hybrid.Bridge.isNative` true, the desktop one makes it
    /// false, and the same string without `Hybrid()` is false too.
    #[test]
    fn the_native_bridge_user_agent_says_android_hybrid_and_keeps_the_cordial_channel() {
        let ua = native_bridge_user_agent(DESKTOP_UA, BROWSER_UA).expect("the version is in the string");
        assert!(ua.starts_with(&format!("{BROWSER_UA}  ROBLOX ")), "{ua}");
        assert!(ua.contains("ROBLOX Android App 2.738.1397 Tablet Hybrid()"), "{ua}");
        assert!(ua.ends_with("Cordial RobloxApp/2.738.1397 (GlobalDist; Cordial)"), "{ua}");
        assert!(!ua.contains("Windows") && !ua.contains("GooglePlayStore"), "{ua}");
        // The engine's own User-Agent is untouched: only the window changes.
        assert!(DESKTOP_UA.contains("Windows App"));
        // An engine that names no device makes the same window.
        let bare = "RobloxApp/2.738.1397(GlobalDist; Cordial)";
        assert_eq!(native_bridge_user_agent(bare, BROWSER_UA), Some(ua));
    }

    #[test]
    fn a_user_agent_that_is_already_android_hybrid_is_kept_as_it_is() {
        let already = "Mozilla/5.0 AppleWebKit/537.36 ROBLOX Android App 2.738.1397 Tablet \
            Hybrid()  GooglePlayStore RobloxApp/2.738.1397 (GlobalDist; GooglePlayStore)";
        assert_eq!(native_bridge_user_agent(already, BROWSER_UA).as_deref(), Some(already));
    }

    #[test]
    fn no_version_means_no_native_user_agent_rather_than_an_invented_one() {
        for ua in ["", "Mozilla/5.0", "x RobloxApp/ (GlobalDist)", "x RobloxApp/2. y", "x RobloxApp/.2 y"] {
            assert_eq!(native_bridge_user_agent(ua, BROWSER_UA), None, "{ua:?}");
        }
    }

    #[test]
    fn a_window_gets_the_native_user_agent_only_when_it_asks() {
        let plain = window_user_agent(false, Some(DESKTOP_UA.into()), BROWSER_UA);
        assert_eq!(plain.as_deref(), Some(DESKTOP_UA));
        let native = window_user_agent(true, Some(DESKTOP_UA.into()), BROWSER_UA).expect("a string");
        assert!(native.contains("Android App") && native.contains("Hybrid()"), "{native}");
        // Asking for the bridge with nothing to build it from keeps what there is.
        assert_eq!(window_user_agent(true, Some("no version".into()), BROWSER_UA).as_deref(), Some("no version"));
        assert_eq!(window_user_agent(true, None, BROWSER_UA), None);
        assert_eq!(window_user_agent(false, None, BROWSER_UA), None);
        // An app token alone describes no browser.
        let bare = "RobloxApp/2.738.1397(GlobalDist; Cordial)";
        let page = window_user_agent(false, Some(bare.into()), BROWSER_UA);
        assert_eq!(page, Some(format!("{BROWSER_UA} {bare}")));
    }

    /// The parser only knows what the engine wrote. Whether a window needs the
    /// bridge is decided by whoever knows what it is for, so a parsed request
    /// never asks for it on its own.
    #[test]
    fn a_parsed_open_window_never_asks_for_the_native_bridge() {
        let request = parse_open_window(r#"{"url":"https://www.roblox.com/x"}"#, &stand_in_keys()).unwrap();
        assert!(!request.native_bridge);
    }

    #[test]
    fn a_refused_open_captcha_view_never_reaches_the_presenter() {
        let mut called = false;
        let outcome = dispatch_app_bridge(OPEN_CAPTCHA_VIEW, "garbage", |_| called = true);
        assert!(matches!(outcome, AppBridgeOutcome::Refused(_)), "{outcome:?}");
        assert!(!called);
    }

    #[test]
    fn a_web_window_uses_the_mode_saved_for_the_signed_in_account() {
        let saved = |mode: &str| {
            format!(
                r#"{{"UserId":"7","AuthenticatedTheme":"dark","DeviceLevelTheme":"{{\"8\":\"dark\",\"7\":\"{mode}\"}}"}}"#
            )
        };
        assert_eq!(page_theme(&saved("light")), "light");
        assert_eq!(page_theme(&saved("systemLight")), "light");
        assert_eq!(page_theme(&saved("systemDark")), "dark");
        assert_eq!(page_theme(r#"{"UserId":"7","AuthenticatedTheme":"dark"}"#), "dark");
        assert_eq!(page_theme("not json"), "system");
    }

    /// Does not touch `PRESENTER`, so it cannot race with
    /// `set_presenter_keeps_the_first_installation`.
    #[test]
    fn the_synthetic_request_is_visibly_a_diagnostic() {
        let request = synthetic_open_window_request("https://www.roblox.com/home".to_string());
        assert_eq!(request.url, "https://www.roblox.com/home");
        assert_eq!(request.title.as_deref(), Some("CORDIAL_WEBVIEW_TEST"));
        assert!(!request.hide_header, "a hidden header would hide the fact this is synthetic");
        assert!(request.back_button_visible);
        assert!(request.show_domain_as_title, "the title bar must show the real host, not a guess");
    }
}
