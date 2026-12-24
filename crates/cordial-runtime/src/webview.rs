//! Roblox's in-experience web window, and the protocol the engine drives it with.
//!
//! This is what opens for account settings, buying Robux and any other link the
//! client keeps inside itself. With nobody answering, those buttons do nothing at
//! all: no error, no window, no log line.
//!
//! ## The protocol is the engine's, and it describes itself
//!
//! `libroblox.so` exports twenty-three natives on
//! `com/roblox/protocols/webview/WebViewProtocol`, mostly getters for the
//! protocol's name, the message identifiers and the JSON keys inside them.
//! **Ask the build being run; do not hardcode them.** A hardcoded `"url"` works
//! until Roblox renames it and then fails silently, with a window that has no
//! address. The getters are called through the same "static, zero-argument native
//! returning String" shim as deep links (`native/deeplink.cpp`).
//!
//! ## Transport
//!
//! `com.roblox.universalapp.messagebus.MessageBus`, the bus deep links use
//! (`docs/analysis/webview-surface.md`, "The transport"). Receiving `openWindow`
//! is `getMessageId("WebView", "openWindow")`, then
//! `doSubscribeRaw(id, callback, false)`, and the callback's `run(String)` gets
//! the raw JSON. The callback and `Connection` classes are registered by
//! `native/clipboard.cpp`'s `register_clipboard_classes`: **this module must not
//! register them again**, because a second registration of the same class name
//! overwrites the first and silently breaks the clipboard subscription.
//! `cordial_messagebus_subscribe` is keyed by message id, so each subscriber gets
//! its own `Subscription`.
//!
//! [`find_bus_natives`] and [`report_bus_natives`] are an early diagnostic, run
//! from `bin/load/` before `nativeRetryInit`, when there is no app bridge to
//! subscribe against yet. [`arm`] does the real work, later, once the AGDK handle
//! exists.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::OnceLock;

/// The class the whole protocol hangs off.
pub const CLASS: &str = "com/roblox/protocols/webview/WebViewProtocol";

/// `com/roblox/universalapp/messagebus/MessageBus`, named once here for the
/// close-handshake calls below. `deeplink.rs` keeps its own copy of the same
/// literal (`BUS`) rather than importing this one, because that module
/// predates this one and the two have no dependency on each other worth
/// creating for one shared string.
const BUS: &str = "com/roblox/universalapp/messagebus/MessageBus";

/// The getters worth reading, by the native symbol that answers each.
///
/// Not every export is here: the two `getFFlag...` natives return `boolean`
/// rather than `String` and need a different call shape, and
/// `signalJavascriptCallback` takes arguments and is not a getter at all. Those
/// are left for when there is something to say with them, rather than called to
/// make a list look complete.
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
/// `symbol` resolves a JNI native by name — the same lookup `bin/load/` already
/// does for every other engine entry point. A getter that is not exported is
/// recorded rather than treated as fatal: Roblox adds and removes these between
/// builds, and one missing name is a fact worth printing, not a reason to
/// abandon the other fifteen.
pub fn read_vocabulary(mut symbol: impl FnMut(&str) -> Option<*mut c_void>) -> Vocabulary {
    let mut entries = Vec::new();
    let mut missing = Vec::new();
    for (label, getter) in STRING_GETTERS {
        let name = format!("Java_com_roblox_protocols_webview_WebViewProtocol_{getter}");
        match symbol(&name) {
            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            Some(f) => match unsafe { cordial_linker_sys::game_activity::call_static_ret_string(f, CLASS) } {
                Ok(v) => entries.push((*label, v)),
                // A getter that is exported and then fails is a different fact
                // from one that is absent, and conflating them would hide it.
                Err(e) => entries.push((*label, format!("<error: {e}>"))),
            },
            None => missing.push(*getter),
        }
    }
    Vocabulary { entries, missing }
}

/// Print what was read.
///
/// Verbose on purpose. This is the only record of what the protocol's names are
/// in a given build, and the next piece of work — receiving a message — cannot
/// start without it.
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
///
/// Finding a native and being able to call it are different facts —
/// `getMessageId` is found by every build that has ever been run against this
/// module, and it is still not called. See the module doc for why.
pub fn find_bus_natives(mut symbol: impl FnMut(&str) -> Option<*mut c_void>) -> BusNatives {
    BusNatives {
        get_message_id: symbol("Java_com_roblox_universalapp_messagebus_MessageBus_getMessageId").is_some(),
        do_subscribe_raw: symbol("Java_com_roblox_universalapp_messagebus_MessageBus_doSubscribeRaw").is_some(),
    }
}

/// Print what [`find_bus_natives`] found. This runs before `nativeRetryInit`,
/// while the app bridge that `doSubscribeRaw` needs to call into does not
/// exist yet — so finding both natives here is a fact worth logging, not
/// grounds to subscribe from this spot. [`arm`] is the call that actually
/// subscribes, made later once there is a bridge to subscribe against.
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

// -------------------------------------------------------------- subscribing
//
// `native/clipboard.cpp` carries the C++ half of this: `RawCallback` and
// `Connection` are classes it registers once for the whole process (never
// again here — see that file's header for the second-registration bug that
// already happened once), and `cordial_messagebus_subscribe` keeps one
// `Subscription` per message id in a map, so this subscription and
// clipboard's own live independently. Declared again here, rather than made
// `pub` in `crate::android::clipboard` and imported, because that file is off
// limits to edit for this change and an `extern "C"` block naming symbols the
// linker already provides is not a second definition of anything — both
// modules are just callers of the same three C++ functions.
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

// --------------------------------------------------------------- user agent
//
// `native/init_params.cpp`'s `build_user_agent` is what fills
// `InitParams.userAgent` -- the string the engine's own HTTP client sends.
// `cordial_build_user_agent` hands the identical bytes out to Rust, so the
// desktop web view (`cordial_window::webview::open`) and
// `NativeGLInterface.setWebviewUserAgent` (`bin/load/`'s call, beside the
// other `NativeGLInterface` calls) can present the same client the engine
// already told the server it was, rather than a second, Rust-side
// recomputation that could silently drift from it.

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

/// The exact `User-Agent` `InitParams.userAgent` was built with.
///
/// `None` only if the string somehow does not fit a buffer four times the
/// size of `build_user_agent`'s own 512-byte `snprintf` target, or is not
/// valid UTF-8 -- neither of which that function's fixed format string and
/// numeric/ASCII fields can produce. A real failure here is worth seeing
/// rather than silently falling back to no User-Agent at all, which is why
/// this returns `Option` instead of an empty string on error.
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
// Everything above this point receives the message and, until this change,
// only measured it. What follows turns the JSON into something
// `cordial_window::webview::open` can act on, and names the one call site that
// is still missing — see [`set_presenter`].

/// The JSON keys this build's engine uses for an `openWindow` message.
///
/// Read from [`read_vocabulary`] rather than hardcoded, for the reason that
/// function's own doc gives: a literal `"url"` is a guess that holds until
/// Roblox renames the field, and then fails by opening a window with an
/// empty address and no explanation. [`OpenWindowKeys::from_vocabulary`] is
/// the only constructor, so a caller cannot assemble one from guessed
/// strings by accident.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenWindowKeys {
    pub url: String,
    pub title: String,
    pub hide_header: String,
    pub back_button_visible: String,
    pub show_domain_as_title: String,
}

impl OpenWindowKeys {
    /// Pull the five keys `openWindow` needs out of a vocabulary already read
    /// from the running engine. `Err` names every getter that was missing
    /// rather than the first one, because a build missing several of these is
    /// a different fact from a build missing one, and the difference is worth
    /// seeing in a single log line rather than one `arm()` retry at a time.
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

/// An `openWindow` request, parsed and ready to become a
/// `cordial_window::webview::WindowRequest` — kept as this crate's own type
/// rather than that one directly, so [`parse_open_window`] and its tests
/// compile without `webkitgtk6.0-devel` even when the `webview` feature is
/// off (see `Cargo.toml`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenWindowRequest {
    pub url: String,
    pub title: Option<String>,
    pub hide_header: bool,
    pub back_button_visible: bool,
    pub show_domain_as_title: bool,
    /// Whether the page has to run as a page inside an app, with a native
    /// bridge to answer, rather than as a page in a desktop client. Never set
    /// by the parser, which only knows what the engine wrote; set by whoever
    /// knows what the window is for. See [`native_bridge_user_agent`] for what
    /// it changes and why (#83).
    pub native_bridge: bool,
}

/// Parse one `openWindow` payload against this build's own key names.
///
/// `url` is the one field a window cannot open without, so a payload missing
/// it — or carrying it empty — is refused outright rather than opening a
/// blank window that says nothing about why. The three booleans default to
/// `false` when absent, which is [`cordial_window::webview::WindowRequest`]'s
/// own conservative default (see that type's test): a flag the engine did not
/// send is a flag Cordial should not invent an opinion about.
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

/// The largest `.ROBLOSECURITY` value this window will accept.
///
/// Cordial's own bound, not mocktail's copied — `webview_roblox_cookie.h`,
/// which would declare their equivalent constant, is not among the vendored
/// files (`third_party/mocktail-webview/README.md` lists exactly five `.cc`
/// files and one `.h`, and it is not this one), so only their reasoning
/// transfers: a bearer token about to become part of a `Set-Cookie` header
/// needs a ceiling before an oversized one is a bug rather than a feature.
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
/// (`PrepareWebViewRobloxCookie`), Copyright 2026 komaruworld, Apache-2.0 —
/// see `NOTICE` and `third_party/mocktail-webview/`. Rewritten against
/// Cordial's own store rather than translated: mocktail strips a fixed
/// `.ROBLOSECURITY=` prefix off one canonical header read from Android's
/// credential manager, while `crate::cookies::load` hands back a `Jar` whose
/// `expose()`d form is `name=value; name2=value2` for a whole host (see that
/// module's `to_settable`), so this scans for the pair instead of a prefix.
/// What is kept unmodified is the reason for the character-class check: the
/// value is headed for a `Set-Cookie` header WebKit will send over the wire,
/// and a byte outside `cookie-octet` there is a header-injection surface, not
/// a display bug.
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

/// The signed-in session's `.ROBLOSECURITY`, for the profile stored at `dir`,
/// or `None` for "signed out" and "the store could not be read" alike; both
/// mean the window opens without a session, as [`crate::cookies::load`] does.
///
/// Deliberately not called from [`on_open_window`], which runs on whichever
/// thread the engine published from: nothing establishes that it is safe to
/// block that thread on a Secret Service round trip (`secrets.rs`'s
/// `CALL_TIMEOUT` is five seconds).
///
/// Never logs the value, only [`extract_roblosecurity`]'s error strings, which
/// name a reason and never a byte of the cookie.
pub fn roblox_session_cookie(dir: &std::path::Path) -> Option<String> {
    let jars = crate::cookies::load(dir);
    let (_, jar) = jars.iter().find(|(host, _)| host == "roblox.com" || host == ".roblox.com")?;
    match extract_roblosecurity(jar.expose()) {
        Ok(value) => Some(value),
        Err(reason) => {
            tracing::warn!(target: "webview", "stored session is unusable for the web window: {reason}");
            None
        }
    }
}

/// What actually presents a parsed request as a window, installed once by
/// whoever owns a live `cordial_window::host_window::HostWindow`.
///
/// `bin/load/`'s `install_webview_presenter` does it, right after [`arm`], from
/// the GTK-owning thread: its closure marshals onto the GTK thread with
/// `glib::MainContext::default().invoke`, fetches a session cookie via
/// [`roblox_session_cookie`] and calls `cordial_window::webview::open`.
/// [`dev_trigger_open_window`] exercises it without the click an `openWindow`
/// from the engine needs.
type Presenter = dyn Fn(OpenWindowRequest) + Send + Sync;
static PRESENTER: OnceLock<std::sync::Arc<Presenter>> = OnceLock::new();

/// Install the presenter [`on_open_window`] hands parsed requests to. See
/// that type's doc for what a presenter has to do and why nothing here
/// installs one. Only the first call takes effect — later ones are reported,
/// not silently dropped, because two presenters racing to open the same
/// request is a bug worth seeing rather than one that quietly resolves itself
/// in whichever order closures happened to run.
pub fn set_presenter(f: impl Fn(OpenWindowRequest) + Send + Sync + 'static) {
    if PRESENTER.set(std::sync::Arc::new(f)).is_err() {
        tracing::debug!(target: "webview", "set_presenter called twice; the first presenter installed is the one in effect");
    }
}

/// The presenter's close counterpart: what actually makes the currently open
/// window go away when something other than a click on it decided it should.
/// Installed once, from `bin/load/`, the same shape and for the same reason as
/// [`set_presenter`] -- this module knows the engine's message bus, and
/// nothing here can safely touch a `gtk4`/`libadwaita` object, which is why
/// closing goes through a callback into `cordial_window::webview::
/// close_current` rather than this module reaching for one directly.
type CloseHandler = dyn Fn() + Send + Sync;
static CLOSE_HANDLER: OnceLock<std::sync::Arc<CloseHandler>> = OnceLock::new();

/// Install the handler [`on_close_window`] calls once the engine has actually
/// published on `close-window`'s bus id. Only the first call takes effect,
/// the same discipline [`set_presenter`] holds itself to, for the same
/// reason: two handlers racing to close (or fail to close) the same window is
/// a bug worth seeing, not one that resolves itself.
pub fn set_close_handler(f: impl Fn() + Send + Sync + 'static) {
    if CLOSE_HANDLER.set(std::sync::Arc::new(f)).is_err() {
        tracing::debug!(target: "webview", "set_close_handler called twice; keeping the first handler installed");
    }
}

/// The sink `cordial_messagebus_subscribe` calls when the engine publishes on
/// `close-window`'s bus id (`getCloseWindowId`).
///
/// **The engine does not publish this for a join**, which is why the web window
/// staying open is fixed in [`route_as_hybrid_launch`] instead
/// (`docs/analysis/webview-surface.md` section 13). It does publish it in other
/// cases, such as a sign-in challenge it gives up on.
///
/// The payload is not parsed: no window identifier exists in this protocol's
/// vocabulary and Cordial never has more than one window open (see
/// [`report_window_closed`]).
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

/// Drive the installed presenter directly with `url`, bypassing the engine, the
/// message bus and `parse_open_window`.
///
/// **Why this exists.** `openWindow` needs a real click in signed-in UI, and
/// AGENTS.md rules out synthesising input at the compositor; calling Cordial's
/// own code path is not that. Called from one place, `bin/load/`, guarded by
/// `CORDIAL_WEBVIEW_TEST`, which must stay off by default.
///
/// Everything downstream of a real parse still runs, including
/// [`webview_policy::evaluate`], so this cannot open anything a real click could
/// not.
///
/// `title`, `back_button_visible` and `show_domain_as_title` are set rather than
/// left at the parser's `false`, so a screenshot cannot mistake a synthesised
/// window for a real one.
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

/// The request [`dev_trigger_open_window`] hands to the presenter. Split out
/// so the shape can be pinned by a test without touching the process-global
/// `PRESENTER` — see `set_presenter_keeps_the_first_installation`'s own
/// comment for why that static is exercised by exactly one test.
fn synthetic_open_window_request(url: String) -> OpenWindowRequest {
    // The same decision a real `openWindow` gets, from the same screen, so the
    // path that reads the screen is exercised here too. `CORDIAL_WEBVIEW_TEST_NATIVE=1`
    // forces it on, so one page can be opened both ways in one session and the
    // two compared (#83).
    let screen = cordial_linker_sys::game_activity::last_app_ready();
    let native_bridge =
        std::env::var_os("CORDIAL_WEBVIEW_TEST_NATIVE").is_some() || screen_needs_native_bridge(screen.as_deref());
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
// roblox.com decides from the User-Agent whether it is running inside an app
// with a native bridge, and Cordial's default identity says it is not, so a page
// in a web window has nobody to tell when it finishes a task. Windows whose whole
// purpose is to tell the app something are given the identity that says it is.

/// The screen the engine reports (`APP_READY`) while it is asking the platform
/// to run a sign-in challenge: the two-step verification code, the security
/// question, and the checks that follow a password.
///
/// Both #83 reporters' logs have it 60 to 75 ms before the `openWindow`:
/// `APP_READY ChallengeHybridWebView`, then the window. It is the engine saying
/// what the window is for, which is why this is a screen name and not a
/// guess at the window's address.
pub const CHALLENGE_SCREEN: &str = "ChallengeHybridWebView";

/// Whether a window the engine opens while `screen` is up must run with the
/// native bridge.
pub fn screen_needs_native_bridge(screen: Option<&str>) -> bool {
    screen == Some(CHALLENGE_SCREEN)
}

/// The User-Agent that makes roblox.com run its hybrid layer natively.
///
/// Under the desktop identity `Roblox.Hybrid.Bridge.isNative` is `false`, so a
/// page that finishes a sign-in challenge never tells the engine (#83); see
/// `docs/analysis/webview-surface.md` section 10. mocktail and Sober both send
/// this shape to their web views whatever they tell the engine.
///
/// Both tokens are needed, `ROBLOX Android App` and `Hybrid()`. The channel
/// stays `Cordial` rather than borrowing `GooglePlayStore`, and a string that
/// already says Android hybrid is returned as it is. `None` when the version
/// cannot be read out of `engine_ua`, in which case the caller keeps the engine's
/// own string and says so.
pub fn native_bridge_user_agent(engine_ua: &str) -> Option<String> {
    if engine_ua.contains("ROBLOX Android App") && engine_ua.contains("Hybrid()") {
        return Some(engine_ua.to_string());
    }
    let after = engine_ua.split("RobloxApp/").nth(1)?;
    let version: String = after.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    let well_formed = !version.is_empty() && version.len() <= 32 && version.split('.').all(|part| !part.is_empty());
    well_formed.then(|| {
        format!(
            "Mozilla/5.0 AppleWebKit/605.1.15 (KHTML, like Gecko)  ROBLOX Android App \
             {version} Tablet Hybrid()  Cordial RobloxApp/{version} (GlobalDist; Cordial)"
        )
    })
}

// ---------------------------------------------------------- the security check
//
// Sign-in sometimes ends in a security check (bot verification, a security
// code). The engine does not send `openWindow` for it; it sends the app-bridge
// notification `OPEN_CAPTCHA_VIEW` and expects the platform to show the page.
// Cordial printed the notification and dropped it, so sign-in stopped at the
// check (#83).
//
// The payload keys, the page address and the "open it in the web view, close it
// on success, then tell the engine focus is back" sequence are taken from
// mocktail's `roblox_web_view_bridge.cc` (Copyright 2026 komaruworld,
// Apache-2.0; see `NOTICE` and `third_party/mocktail-webview/`) and rewritten
// here. **They are `INFERRED` for this client**: nothing in `docs/traces/` has
// the notification, and a real check cannot be triggered without credentials.

/// The app-bridge notification type the engine sends.
pub const OPEN_CAPTCHA_VIEW: &str = "OPEN_CAPTCHA_VIEW";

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

/// The page to show for an `OPEN_CAPTCHA_VIEW` payload.
///
/// `captchaType` is `login` for a sign-in check, which also needs the
/// credential being signed in with (`cvalueType`: `username`, `email` or
/// `phone_number`, and `cvalue`); anything else is the sign-up check, which
/// needs nothing. Error text never contains the payload, because `cvalue` is a
/// person's username, email address or phone number.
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
///
/// `present` is the presenter, passed in so the mapping can be tested without
/// the process-global [`PRESENTER`].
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
///
/// The payload is not printed (it names the account being signed in), and the
/// address is not either, for the reason [`on_open_window`] gives.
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

/// Start delivering `OPEN_CAPTCHA_VIEW` to [`on_app_bridge`].
///
/// Called once from `bin/load/`, after the presenter is installed. The class hook
/// that reports the notification is registered unconditionally, so a build that
/// never calls this still logs that the engine asked, and says nothing is
/// listening.
pub fn install_app_bridge_sink() {
    cordial_linker_sys::game_activity::app_bridge_set_sink(Some(on_app_bridge));
}

/// Development trigger behind `CORDIAL_WEBVIEW_TEST_CAPTCHA=signup`: send
/// `OPEN_CAPTCHA_VIEW` for the sign-up check through the real C++ hook and sink.
///
/// A real sign-in check needs an account's credentials in the payload, which
/// nothing here should ever fabricate or type, so only the sign-up check can be
/// triggered. It carries nothing but a type, and the page it opens is the
/// public one a new visitor would see.
pub fn dev_trigger_captcha(kind: &str) {
    if kind != "signup" {
        tracing::warn!(target: "webview", "CORDIAL_WEBVIEW_TEST_CAPTCHA={kind:?} is not a check this trigger sends (only `signup`)");
        return;
    }
    cordial_linker_sys::game_activity::app_bridge_test_fire(OPEN_CAPTCHA_VIEW, r#"{"captchaType":"signup"}"#);
}

/// Tell the engine app focus is back, after a security check closed.
///
/// `INFERRED`, as the section above: the call and its three arguments
/// (`AppInput`, empty, `Focused`) are mocktail's, and nothing here has seen the
/// engine act on it. It is the same call whether or not it does anything, so a
/// wrong guess leaves the engine as it was.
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

/// The bus id [`report_window_closed`] publishes on, and the resolved
/// `MessageBus.publishRaw` native to publish it with — both filled by
/// [`arm`], both empty in a build that could not arm the close report. See
/// [`report_window_closed`]'s own doc for why a window closing without
/// either of these set must be loud rather than silent.
static CLOSE_BUS_ID: OnceLock<String> = OnceLock::new();
static PUBLISH_RAW_NATIVE: OnceLock<usize> = OnceLock::new();

/// The resolved `WebViewProtocol.signalJavascriptCallback` native, filled by
/// [`arm`]. See [`forward_bridge_message`] for what calling it does and does
/// not establish.
static SIGNAL_JAVASCRIPT_CALLBACK_NATIVE: OnceLock<usize> = OnceLock::new();

/// The sink `cordial_messagebus_subscribe` calls when the engine publishes
/// `openWindow`.
///
/// Runs on whichever thread the engine published from. Parsing is safe there
/// (no GTK object is touched) but presenting is not, so the parsed request is
/// handed to whatever [`set_presenter`] installed.
///
/// **The URL itself is never printed**, only what
/// `cordial_window::webview_policy::evaluate` says about it, because a Roblox
/// web-view URL can carry a one-time authentication ticket in its query string
/// (`docs/analysis/webview-surface.md` section 4). That module needs no
/// `webkitgtk6.0-devel` and is always compiled, so this does not need the
/// `webview` feature either.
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
            request.native_bridge = screen_needs_native_bridge(screen.as_deref());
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
                None => tracing::warn!(
                    target: "webview",
                    "no presenter installed; nothing will render this window. See \
                     `set_presenter`'s doc in this module for the one remaining call site."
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
    // Called first and unconditionally, because it is a lifecycle call on
    // this protocol. The dex declares `initializeAndroidWebViewProtocol()V`.
    // **Whether calling it is required is not established**: `openWindow`
    // subscribes and fires without it, so it is evidently not a
    // precondition for that half.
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

    // `signalJavascriptCallback` -- resolved here, alongside the protocol's
    // other direct (non-message-bus) native, and stored for
    // [`forward_bridge_message`] to use once a real bridge message arrives.
    // See that function's own doc for the signature this was checked against
    // and what calling it does and does not establish.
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
    // The other host-facing command in the same trio as `openWindow`: the
    // engine asking Cordial to close a window it opened. Best-effort and
    // deliberately not a reason to bail the rest of `arm` out -- a build
    // missing `getCloseWindowId`, or one where this particular subscribe
    // fails, still leaves `openWindow` working, which matters more.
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
    // The close report's bus id, from the same class as `openWindow`'s.
    //
    // **`getHandleWindowCloseId` is the id used here, and that choice is
    // `INFERRED`.** The dex does not label which of `getCloseWindowId` and
    // `getHandleWindowCloseId` is which direction. `get{Open,Close,
    // Mutate}WindowId` are grouped in `libroblox.so`'s export order
    // (`docs/analysis/webview-surface.md` §3c) and in `STRING_GETTERS`,
    // which reads as three engine-to-host commands; "handle" names the thing
    // that consumes a report. If the canvas is still blank after this
    // publishes, that reading is wrong.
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

/// Subscribe to the engine's `openWindow` message.
///
/// Three calls, each depending on the last: `getMessageId` composes the bus id
/// rather than guessing a constant that changes between builds (see
/// [`read_vocabulary`]), `doSubscribeRaw` installs [`on_open_window`], and
/// `Connection.isConnected` is the only honest way to say the subscription is
/// live.
///
/// Call this once the AGDK handle exists and the app bridge has started, as
/// `android::clipboard::arm` is, because the bus has to exist before anything can
/// subscribe; `bin/load/` calls it right before handing control to `looper::pump`.
///
/// **Also arms the other direction**, resolving what [`report_window_closed`]
/// needs to tell the engine a window closed.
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
            "this build is missing {} of openWindow's key getters ({}); a message will \
             arrive and cannot be parsed until they are",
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
/// Raising the engine's Wayland subsurface again (`webview_dialog_closed`) fixes
/// the stacking, but the engine blanks its own drawing when a window opens
/// expecting to be covered, so without this publish the canvas stays blank. It
/// goes to [`arm`]'s cached close-report bus id by `MessageBus.publishRaw`, as
/// `deeplink.rs`'s `publish_url` does for `Game.launch`.
///
/// The payload is `{}`: the protocol's vocabulary has no window identifier,
/// Cordial opens at most one web window at a time, and inventing a key nobody
/// asked for would not be honest.
///
/// A loud no-op if [`arm`] never got this far. Silence would read as "the report
/// was sent" to whoever is looking at a blank canvas.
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

/// The runtime half of the default fix for issue #40/#34, on unless
/// `CORDIAL_WEBVIEW_DISABLE_HYBRID_LAUNCH` is set --
/// `cordial_window::webview`'s own doc on `hybrid_launch_enabled` describes it
/// in full. The shell's injected script wraps `Roblox.Hybrid.Game.launchGame`
/// and posts its JSON payload through `executeRoblox` exactly as any other
/// bridge message; this is what recognises that specific payload on arrival
/// here and answers it differently. Named identically to the shell's own
/// escape hatch so one setting turns the whole feature off on both ends,
/// rather than leaving the shell intercepting a call this half then ignores.
pub fn hybrid_launch_enabled() -> bool {
    std::env::var_os("CORDIAL_WEBVIEW_DISABLE_HYBRID_LAUNCH").is_none()
}

/// Recognises a `Roblox.Hybrid.Game.launchGame` interception inside an ordinary
/// `executeRoblox` message, by `requestType` `"RequestGameJob"` (issue #40).
/// Returns whether the message was claimed; if so [`forward_bridge_message`]
/// must not also forward it to `signalJavascriptCallback`, which expects the
/// "Hybrid Module" envelope (`moduleID`/`functionName`) and not this payload.
///
/// A field present but not a JSON string is treated as absent.
///
/// **Also closes the web window, but only once the publish succeeds**
/// ([`crate::deeplink::publish_hybrid_game_launch`]). The engine publishes no
/// `closeWindow` for a join (`docs/analysis/webview-surface.md` section 13), and
/// closing over a failed publish would strand the player on a blank canvas with
/// no way back to the server list.
fn route_as_hybrid_launch(message: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(message) else {
        return false;
    };
    let Some(object) = value.as_object() else {
        return false;
    };
    // `RequestGameJob` is a specific public server; a private server's Join
    // sends `RequestPrivateGame` with its codes instead, and was left unclaimed
    // here until 2026-09-25, so it went to `signalJavascriptCallback` and did
    // nothing. The request names match mocktail's `roblox_launch_uri.cc`.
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
            // The join is actually on the bus now -- close the same way
            // `close-window` would have, so `WebView.handleWindowClose`
            // still reports it and the canvas-raise in `bin/load/` still runs.
            // See this function's own doc for why this, and not a
            // `close-window` subscription, is what actually closes the
            // window: that subscription is armed and watching, and nothing
            // ever arrives on it.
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
/// The receiving half of `cordial_window::webview::set_bridge_sink`, wired by
/// `bin/load/`'s `install_webview_presenter`; every message has already passed
/// `cordial_window::webview::open`'s policy. With nothing answering, the page
/// falls back to ordinary navigation, so Join opens the game's detail page.
///
/// `signalJavascriptCallback(Ljava/lang/String;)V` is read out of the dex. The
/// shell mirrors mocktail's two measured contracts before calling this:
/// `executeRoblox` supplies the posted object's JSON, `RobloxWKHybrid` the
/// envelope's string `command` property. **A successful call here is not evidence
/// that Join worked**; only a game actually launching is.
///
/// Whether the native is static is unsettled, and matters:
/// [`call_static_strings`] passes the class where an instance method would want
/// its object. A native that does dereference it fails loudly on the error path.
///
/// **The message itself is never logged**, only its length, unless
/// `CORDIAL_LOG=bridge=trace` is set: a bridge command carries whatever the page
/// and engine are discussing, which can include a one-time authentication ticket
/// (`docs/analysis/webview-surface.md` section 4).
pub fn forward_bridge_message(message: &str) {
    // Written for issue #40: the one fact missing from that whole thread was
    // what the Servers page's Join button actually sends, and a length is not
    // enough to answer it. Trace, so off by default, for the same reason
    // `CORDIAL_TRACE_TEXT_SHOW_PASSWORDS` is a switch of its own: a bridge
    // command is exactly as likely to carry a private-server `accessCode` as
    // a text box is to carry a password.
    tracing::trace!(target: "bridge", "bridge message: {message}");
    if hybrid_launch_enabled() && route_as_hybrid_launch(message) {
        return;
    }
    let Some(native) = SIGNAL_JAVASCRIPT_CALLBACK_NATIVE.get() else {
        // Loud, for the same reason `report_window_closed` is: a page that
        // believes its command was delivered, next to a log that said
        // nothing, is precisely the lie AGENTS.md's rule about stubs exists
        // to rule out.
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

/// Convert a parsed request into what `cordial_window::webview::open` takes.
///
/// A one-for-one field mapping, kept as an explicit function rather than
/// inlined at the one call site that needs it (see [`set_presenter`]'s doc)
/// so that call site is a conversion plus an `open()` call and nothing more.
/// `roblox_session_cookie` is threaded through rather than looked up here,
/// because [`roblox_session_cookie`] and this conversion have different
/// callers in mind — a presenter fetches the cookie itself, on whatever
/// thread it decided was safe to do a Secret Service round trip on, and
/// passes the result in.
#[cfg(feature = "webview")]
pub fn to_shell_request(
    request: &OpenWindowRequest,
    roblox_session_cookie: Option<String>,
    theme: &'static str,
) -> cordial_window::webview::WindowRequest {
    cordial_window::webview::WindowRequest {
        url: request.url.clone(),
        title: request.title.clone(),
        hide_header: request.hide_header,
        show_domain_as_title: request.show_domain_as_title,
        back_button_visible: request.back_button_visible,
        roblox_session_cookie,
        theme: Some(theme),
        // Same string `setWebviewUserAgent` gives the engine (see
        // `bin/load/`'s call, wired beside the other `NativeGLInterface`
        // natives) -- one source of truth in `user_agent()` above, so the
        // view and the engine cannot disagree about what this client claims
        // to be. `None` here means `cordial_window::webview::open` leaves
        // WebKitGTK's own default in place rather than fabricating a string;
        // see that module for why a mismatch is worse than a fallback.
        //
        // The one exception is a window that has to run with the native
        // bridge, which gets the Android hybrid shape of the same identity.
        user_agent: window_user_agent(request.native_bridge, user_agent()),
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

/// The User-Agent one window is opened with. Split from [`to_shell_request`]
/// so the choice can be tested without a native shim to ask.
pub fn window_user_agent(native_bridge: bool, engine_ua: Option<String>) -> Option<String> {
    if !native_bridge {
        return engine_ua;
    }
    match engine_ua.as_deref().and_then(native_bridge_user_agent) {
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

    /// An absent getter must be reported as absent rather than as an empty
    /// answer: "this build has no `getHideHeaderKey`" and "`getHideHeaderKey`
    /// returned an empty string" would need different work, and a caller that
    /// cannot tell them apart will do the wrong one.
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

    /// `arm` must bail out before touching any of the `extern "C"` functions
    /// when the vocabulary getters are not exported — a build with none of
    /// this protocol must not crash trying to subscribe to it. Nothing here
    /// should ever reach `cordial_messagebus_subscribe`, so the only failure
    /// mode this rules out is a panic or a call into unresolved FFI.
    ///
    /// This is as far as `arm` can be exercised without a running engine:
    /// every path past this point calls into `cordial-linker-sys` with a
    /// function pointer the callee dereferences, and a test has no real JNI
    /// environment to hand it one that would not crash. The rest of `arm` —
    /// `getMessageId` composing a bus id, `doSubscribeRaw` installing the
    /// callback, `Connection.isConnected` reporting live — is established by
    /// running the client and reading what it printed, not by a unit test.
    #[test]
    fn arm_does_nothing_when_the_vocabulary_is_not_exported() {
        arm(|_| None);
        assert!(connected().is_none(), "a bare arm() with nothing exported must not connect");
    }

    /// A stand-in vocabulary for the parsing tests below. **Not a claim about
    /// what any real build's `getUrlKey` and friends return** — nobody has
    /// run a signed-in client and watched `openWindow` fire (see this
    /// module's doc and `docs/analysis/webview-surface.md` §6, "not
    /// established"), so the true key strings are unknown here. What is
    /// tested is [`parse_open_window`]'s behaviour given *some* self-
    /// consistent vocabulary, which is everything a unit test can honestly
    /// claim without a running engine.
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

    /// A constructed payload shaped like a real `openWindow` message under
    /// `stand_in_keys()` — **not a captured one**. Reproducing a real one
    /// needs a click in a signed-in client, which this session could not do
    /// (AGENTS.md's caution on synthesised input, and the task's own
    /// instruction not to sign in). The one real observation on record is a
    /// log line reading "90 bytes" with no field-level content in it, so
    /// this cannot even be checked against that shape beyond order of
    /// magnitude. It is included because it is the honest version of what
    /// was asked for, not a stand-in for the real thing.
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

    /// `set_presenter` records only the first installation, deterministically
    /// — a second one is reported rather than silently replacing or being
    /// silently ignored. Run in isolation from the other `PRESENTER` state
    /// this file's tests might otherwise race on: this is the only test that
    /// touches it, so no lock is needed beyond that.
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

    /// Same discipline as [`set_presenter_keeps_the_first_installation`], for
    /// the close side: `set_close_handler` must keep the first installation
    /// rather than let a second one silently win or silently do nothing. Runs
    /// against `on_close_window` directly rather than through
    /// `cordial_messagebus_subscribe`, which needs a real JNI environment
    /// this test has none of -- the same limit `arm_does_nothing_when_the_
    /// vocabulary_is_not_exported`'s own doc gives for why `arm` cannot be
    /// exercised further here.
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

    /// `CORDIAL_WEBVIEW_TEST`'s request must carry chrome that marks it as a
    /// synthesised one -- a plain header with the domain hidden would be
    /// indistinguishable from a real request that happened to ask for the
    /// same thing, defeating the reason this diagnostic sets them at all (see
    /// `dev_trigger_open_window`'s own doc). Deliberately does not touch
    /// `PRESENTER`, so it cannot race with `set_presenter_keeps_the_first_installation`.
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

    /// The window the engine opens for a sign-in challenge is the one that must
    /// reach the app, and nothing else is changed by it: Join works under the
    /// desktop identity (#40) and is not to be put at risk by a fix for sign-in.
    #[test]
    fn only_the_challenge_screen_asks_for_the_native_bridge() {
        assert!(screen_needs_native_bridge(Some("ChallengeHybridWebView")));
        for other in ["Login", "Home", "Landing", "Startup", "", "challengehybridwebview"] {
            assert!(!screen_needs_native_bridge(Some(other)), "{other:?}");
        }
        assert!(!screen_needs_native_bridge(None), "no screen reported yet");
    }

    /// Measured on 2026-10-16 against roblox.com: this string and mocktail's
    /// make `Roblox.Hybrid.Bridge.isNative` true, the desktop one makes it
    /// false, and the same string without `Hybrid()` is false too.
    #[test]
    fn the_native_bridge_user_agent_says_android_hybrid_and_keeps_the_cordial_channel() {
        let ua = native_bridge_user_agent(DESKTOP_UA).expect("the version is in the string");
        assert!(ua.contains("ROBLOX Android App 2.738.1397 Tablet Hybrid()"), "{ua}");
        assert!(ua.ends_with("Cordial RobloxApp/2.738.1397 (GlobalDist; Cordial)"), "{ua}");
        assert!(!ua.contains("Windows") && !ua.contains("GooglePlayStore"), "{ua}");
        // The engine's own User-Agent is untouched: only the window changes.
        assert!(DESKTOP_UA.contains("Windows App"));
    }

    #[test]
    fn a_user_agent_that_is_already_android_hybrid_is_kept_as_it_is() {
        let already = "Mozilla/5.0 AppleWebKit/537.36 ROBLOX Android App 2.738.1397 Tablet \
            Hybrid()  GooglePlayStore RobloxApp/2.738.1397 (GlobalDist; GooglePlayStore)";
        assert_eq!(native_bridge_user_agent(already).as_deref(), Some(already));
    }

    #[test]
    fn no_version_means_no_native_user_agent_rather_than_an_invented_one() {
        for ua in ["", "Mozilla/5.0", "x RobloxApp/ (GlobalDist)", "x RobloxApp/2. y", "x RobloxApp/.2 y"] {
            assert_eq!(native_bridge_user_agent(ua), None, "{ua:?}");
        }
    }

    #[test]
    fn a_window_gets_the_native_user_agent_only_when_it_asks() {
        let plain = window_user_agent(false, Some(DESKTOP_UA.into()));
        assert_eq!(plain.as_deref(), Some(DESKTOP_UA));
        let native = window_user_agent(true, Some(DESKTOP_UA.into())).expect("a string");
        assert!(native.contains("Android App") && native.contains("Hybrid()"), "{native}");
        // Asking for the bridge with nothing to build it from keeps what there is.
        assert_eq!(window_user_agent(true, Some("no version".into())).as_deref(), Some("no version"));
        assert_eq!(window_user_agent(true, None), None);
        assert_eq!(window_user_agent(false, None), None);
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
