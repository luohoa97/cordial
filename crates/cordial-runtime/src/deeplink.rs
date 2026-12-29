//! `roblox-player://` and `roblox://`: a URL from a browser click, into the
//! engine. The shell registers the handler and passes `--join-url <url>`.
//!
//! The engine never asks for a URL: on Android Roblox's Java calls inward, so
//! Cordial makes those calls (`native/deeplink.cpp`,
//! `docs/analysis/deep-links.md`). It takes `roblox://` and `robloxmobile://`
//! only, so [`translate`] rewrites the desktop `roblox-player:` link.
//!
//! **The URL is hostile input.** [`validate`] caps its length, scheme and
//! character set before anything else sees it. It never reaches a shell, a path
//! or a format string, only a JNI `String` argument.
//!
//! **Its contents are not printed**: `accessCode` and `linkCode` are
//! private-server capabilities and `gameinfo` is a live ticket. Report only the
//! scheme, parameter names and length ([`JoinUrl::describe`]).

use cordial_linker_sys as linker;

/// `com.roblox.universalapp.linking.JNIBaseUrlProtocol`.
const BASE_URL: &str = "com/roblox/universalapp/linking/JNIBaseUrlProtocol";
/// `com.roblox.universalapp.linking.JNIWebLoginProtocol`.
const WEB_LOGIN: &str = "com/roblox/universalapp/linking/JNIWebLoginProtocol";
/// `com.roblox.universalapp.linking.JNILinkingProtocol`.
const LINKING: &str = "com/roblox/universalapp/linking/JNILinkingProtocol";
/// `com.roblox.universalapp.messagebus.MessageBus`.
const BUS: &str = "com/roblox/universalapp/messagebus/MessageBus";

/// The engine's own names for the messages a URL travels on, read from a running
/// engine by [`probe`] (deep-links.md §4):
///
/// ```text
/// getProtocolName      -> "Linking"
/// getDetectURLId       -> "Linking.detectURL"
/// getPendingURLId      -> "Linking.pendingURL"
/// getHandleLuaURLId    -> "Linking.handleLuaURL"
/// getHandlePlatformURLId -> "Linking.handlePlatformURL"
/// getUrlKey            -> "url"
/// ```
///
/// A game link published on `Linking.detectURL` produces a `Game.launch`.
const DETECT_URL: &str = "Linking.detectURL";

/// `JNIExperienceProtocol.getLaunchId()` answers with this, read from a running
/// engine. It is the message the app shell publishes when it wants an
/// experience launched, so it is the observable that says a link was understood.
const GAME_LAUNCH: &str = "Game.launch";

/// The longest URL Cordial will carry: well clear of any real link, and it stops
/// a web page walking a megabyte of query into a JNI `String`.
const MAX_LEN: usize = 2048;

/// The two schemes Cordial claims. roblox.com emits both.
const SCHEMES: [&str; 2] = ["roblox-player", "roblox"];

/// A URL that has passed [`validate`]. Construct it no other way.
#[derive(Clone, PartialEq, Eq)]
pub struct JoinUrl {
    raw: String,
    scheme: &'static str,
}

impl JoinUrl {
    /// The URL itself. Named rather than a `Deref` or `Display`, so every place
    /// the raw value escapes is greppable.
    pub fn expose(&self) -> &str {
        &self.raw
    }

    /// Which of the two schemes this arrived on.
    pub fn scheme(&self) -> &'static str {
        self.scheme
    }

    /// What is safe to print: the scheme, the parameter names, and the length,
    /// never a parameter value (deep-links.md §6.3).
    pub fn describe(&self) -> String {
        let names = self.parameter_names();
        if names.is_empty() {
            return format!("{}:// ({} bytes, no parameters)", self.scheme, self.raw.len());
        }
        format!("{}:// with {} ({} bytes; values not shown)", self.scheme, names.join(", "), self.raw.len())
    }

    /// The parameter names in this link, in order. Fails closed: a token with no
    /// separator, or a name that is not identifier-shaped, may be a fragment of a
    /// value such as `gameinfo` and is dropped.
    fn parameter_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = match self.desktop_payload() {
            // `key:value` joined by `+`. The version number leads and carries no
            // colon, so it drops out here without needing a special case.
            Some(payload) => payload
                .split('+')
                .filter_map(|t| t.split_once(':').map(|(k, _)| k))
                .filter(|k| is_identifier(k))
                .collect(),
            // `?a=1&b=2`, with the path before the first `?` carrying no `=` and
            // so contributing nothing.
            None => self
                .payload()
                .split(['&', '?'])
                .filter_map(|t| t.split_once('=').map(|(k, _)| k))
                .filter(|k| is_identifier(k))
                .collect(),
        };
        names.dedup();
        names
    }

    /// Everything after the scheme, leading slashes stripped: `roblox://` has
    /// two, the desktop form none, and GIO turns it into three.
    fn payload(&self) -> &str {
        self.raw.split_once(':').map(|(_, rest)| rest.trim_start_matches('/')).unwrap_or_default()
    }

    /// The payload, when this link is in the desktop launcher's form:
    ///
    /// ```text
    /// roblox-player:1+launchmode:play+gameinfo:<ticket>+placelauncherurl:<encoded>+…
    /// ```
    ///
    /// Recognised by the leading all-digits version, because
    /// `roblox-player://placeId=1818` is the query shape. Anything else falls
    /// through to that shape, which prints nothing it cannot name.
    fn desktop_payload(&self) -> Option<&str> {
        if self.scheme != "roblox-player" {
            return None;
        }
        let payload = self.payload();
        let (version, _) = payload.split_once('+')?;
        let numbered = !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit());
        numbered.then_some(payload)
    }
}

/// Whether a name is safe to print: identifier-shaped and short, so a fragment of
/// a value split on a separator does not reach a log.
fn is_identifier(s: &str) -> bool {
    !s.is_empty() && s.len() <= 40 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

impl std::fmt::Debug for JoinUrl {
    /// Reports the shape, never the value — so a stray `{:?}` in a future
    /// caller cannot leak a join link into a log.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "JoinUrl({})", self.describe())
    }
}

/// Accept a URL, or say why not. Every rejection is a string the user sees.
pub fn validate(raw: &str) -> Result<JoinUrl, String> {
    if raw.is_empty() {
        return Err("--join-url was given an empty string".into());
    }
    if raw.len() > MAX_LEN {
        return Err(format!("--join-url is {} bytes and the limit is {MAX_LEN}", raw.len()));
    }
    // Printable ASCII only: control characters could forge a log line, and a
    // browser would have percent-encoded anything else.
    if let Some(bad) = raw.bytes().position(|b| !(0x21..=0x7e).contains(&b)) {
        return Err(format!("--join-url has a character that is not printable ASCII at byte {bad}"));
    }
    let (scheme, _) = raw.split_once(':').ok_or_else(|| "--join-url has no scheme".to_string())?;
    // Schemes are case-insensitive (RFC 3986 §3.1), and a browser is entitled
    // to hand over `Roblox-Player://`.
    let lower = scheme.to_ascii_lowercase();
    let scheme = SCHEMES
        .iter()
        .find(|s| **s == lower)
        .ok_or_else(|| format!("--join-url has scheme {lower:?}; Cordial handles {}", SCHEMES.join(" and ")))?;
    Ok(JoinUrl { raw: raw.to_string(), scheme })
}

/// `PlaceLauncher.ashx` parameters that pick a *particular server*, compared
/// lower-cased. Flattening such a link to its place would join a different server
/// from the one clicked, so [`translate`] carries each or refuses the link. The
/// launcher's `request` kind is not consulted: its names are unmeasured.
const SERVER_SELECTING: [&str; 5] = ["accesscode", "linkcode", "reservedserveraccesscode", "gameid", "jobid"];

/// The engine's own name for a server-picking launcher parameter. `gameid` and
/// `jobid` both name a running server, `gameInstanceId`.
fn server_key(launcher_key: &str) -> Option<&'static str> {
    match launcher_key {
        "accesscode" => Some("accessCode"),
        "linkcode" => Some("linkCode"),
        "reservedserveraccesscode" => Some("reservedServerAccessCode"),
        "gameid" | "jobid" => Some("gameInstanceId"),
        _ => None,
    }
}

/// What [`translate`] made of the link.
#[derive(Debug)]
pub enum Translated {
    /// Already in a form the engine's own pattern matches. Deliver it unchanged.
    AsIs,
    /// A desktop link, rewritten into the mobile form. `dropped` names the
    /// launcher-URL parameters that were not carried, so that a link which
    /// behaves differently from the click says which parameter explains it.
    To { url: JoinUrl, dropped: Vec<String> },
    /// A desktop link this will not translate, and why — in parameter names,
    /// never values.
    Refused(String),
}

/// `CORDIAL_DEEPLINK_CARRY_TICKET=1`: pass the browser's sign-in ticket on.
///
/// **Off unless asked for, because `gameinfo` is a live one-time credential**, and
/// whether this engine redeems it is unverified (deep-links.md §6.2). The shell's
/// `settings.set` can change it for the next link (ADR-044).
pub fn carry_ticket() -> bool {
    carry_ticket_cell().load(std::sync::atomic::Ordering::Relaxed)
}

fn carry_ticket_cell() -> &'static std::sync::atomic::AtomicBool {
    static ON: std::sync::OnceLock<std::sync::atomic::AtomicBool> = std::sync::OnceLock::new();
    ON.get_or_init(|| {
        std::sync::atomic::AtomicBool::new(matches!(
            std::env::var("CORDIAL_DEEPLINK_CARRY_TICKET").ok().as_deref(),
            Some("1")
        ))
    })
}

/// Change whether a browser sign-in ticket is passed on, in a running client.
pub fn set_carry_ticket(on: bool) {
    carry_ticket_cell().store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether a ticket is shaped like one, and so may be formatted into a URL.
/// **Nothing from a browser may add a parameter to this URL**, so no `&`, `?`,
/// `#` or space. A ticket that fails is dropped and the link kept.
fn ticket_shaped(ticket: &str) -> bool {
    !ticket.is_empty()
        && ticket.len() <= 2048
        && ticket.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

/// Rewrite roblox.com's desktop launch link into the mobile one the engine
/// matches, or say why not. The play button emits:
///
/// ```text
/// roblox-player:1+launchmode:play+gameinfo:<ticket>+placelauncherurl:<encoded>+launchtime:…
/// ```
///
/// The `placelauncherurl` decodes to a `PlaceLauncher.ashx` query; its `placeId`
/// and any server it picks ([`SERVER_SELECTING`]) go into
/// `roblox://experiences/start`, and the rest is dropped. `gameinfo` is dropped
/// unless [`carry_ticket`] is on, and it is not established whether a join needs
/// it (`docs/analysis/deep-links.md`).
pub fn translate(url: &JoinUrl) -> Translated {
    let Some(payload) = url.desktop_payload() else {
        return Translated::AsIs;
    };

    let mut launch_mode = None;
    let mut launcher = None;
    let mut ticket = None;
    for token in payload.split('+') {
        // A token with no colon is the leading version number, or a fragment of
        // a value that contained a `+`. Neither is a parameter, and guessing
        // which is which is exactly what this must not do.
        let Some((key, value)) = token.split_once(':') else {
            continue;
        };
        match key.to_ascii_lowercase().as_str() {
            "launchmode" => launch_mode = Some(value),
            "placelauncherurl" => launcher = Some(value),
            // Kept only if the setting says so, and never printed. See
            // `carry_ticket`.
            "gameinfo" => ticket = Some(value),
            _ => {}
        }
    }

    // Only `play` asks to join an experience (`app` opens the client, `edit` is
    // Studio). The value is not printed: nothing from a browser click is.
    if let Some(mode) = launch_mode {
        if !mode.eq_ignore_ascii_case("play") {
            return Translated::Refused(
                "this link's launchmode is not play, so it is not a request to join an experience".into(),
            );
        }
    }

    let Some(launcher) = launcher else {
        return Translated::Refused(
            "this link carries no placelauncherurl, so there is no place id in it to translate".into(),
        );
    };
    let launcher = match percent_decode(launcher) {
        Ok(v) => v,
        Err(e) => return Translated::Refused(format!("its placelauncherurl {e}")),
    };

    let query = launcher.split_once('?').map(|(_, q)| q).unwrap_or_default();
    let mut place = None;
    let mut server: Vec<(&'static str, &str)> = Vec::new();
    let mut blocking: Vec<&str> = Vec::new();
    let mut dropped: Vec<String> = Vec::new();
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        let lower = key.to_ascii_lowercase();
        if lower == "placeid" {
            place = Some(value);
        } else if let Some(known) = SERVER_SELECTING.iter().find(|s| **s == lower) {
            // Carried under the engine's own name, or the link is refused.
            match (server_key(known), url_value_safe(value)) {
                (Some(engine_key), true) => server.push((engine_key, value)),
                _ => blocking.push(known),
            }
        } else if is_identifier(key) {
            dropped.push(key.to_string());
        }
    }

    if !blocking.is_empty() {
        return Translated::Refused(format!(
            "its placelauncherurl carries {} in a form Cordial cannot pass on safely; carrying \
             only the place id would join a different server from the one clicked",
            blocking.join(", ")
        ));
    }
    let Some(place) = place else {
        return Translated::Refused("its placelauncherurl names no placeId, so there is nothing to join".into());
    };
    // Digits only and short (place ids are 64-bit), which is what makes building
    // the link by formatting safe.
    if place.is_empty() || place.len() > 20 || !place.bytes().all(|b| b.is_ascii_digit()) {
        return Translated::Refused(
            "its placelauncherurl's placeId is not a number, and Cordial will not invent one".into(),
        );
    }

    // This exact form is the one measured to produce a `Game.launch`.
    let carried = ticket.filter(|_| carry_ticket()).filter(|t| ticket_shaped(t));
    let suffix = match carried {
        // `ticket` is a query key this build's `libroblox.so` names and its link
        // pattern admits. **A guess with evidence, not a measurement**
        // (deep-links.md §6.2).
        Some(t) => format!("&ticket={t}"),
        None => String::new(),
    };

    let mut selecting = String::new();
    for (key, value) in &server {
        selecting.push('&');
        selecting.push_str(key);
        selecting.push('=');
        selecting.push_str(value);
    }
    match validate(&format!("roblox://experiences/start?placeId={place}{selecting}{suffix}")) {
        Ok(url) => Translated::To { url, dropped },
        // Unreachable as long as the digit check above holds, and reported
        // rather than unwrapped because a panic here would be a browser click
        // taking the client down.
        Err(e) => Translated::Refused(format!("the link it translates to is not one Cordial takes: {e}")),
    }
}

/// Percent-decode `placelauncherurl`. Strict, since a malformed escape means the
/// link is not the shape claimed: the result must be printable ASCII, space
/// included.
fn percent_decode(s: &str) -> Result<String, String> {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'%' {
            out.push(bytes[i] as char);
            i += 1;
            continue;
        }
        let hex = bytes
            .get(i + 1..i + 3)
            .and_then(|h| std::str::from_utf8(h).ok())
            .ok_or_else(|| "ends in a percent escape that is cut short".to_string())?;
        let byte = u8::from_str_radix(hex, 16)
            .map_err(|_| "has a percent escape that is not two hexadecimal digits".to_string())?;
        if !(0x20..=0x7e).contains(&byte) {
            return Err("has a percent escape for a character that is not printable".into());
        }
        out.push(byte as char);
        i += 3;
    }
    Ok(out)
}

/// What was *done* with the link at cold start, not whether it worked: that is
/// only known once the app shell is up ([`tick`]).
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A `maybeHandleColdStartProtocolLaunch` claimed the URL outright. Nothing
    /// further is published and nothing further is expected.
    Claimed(&'static str),
    /// On the engine's message bus. Whether the app shell acts on it is
    /// reported later, by [`tick`].
    Published,
    /// Waiting for the app shell to sign in, and published by [`tick`] when it
    /// has. Whether it joined is in the engine's own log, not in a report here.
    Held,
    /// The build exports none of it — a Roblox update moved the natives, which
    /// is a different problem from a link nobody wanted.
    NoSurface,
}

/// Hand the URL to the engine.
///
/// Called after `nativeAppBridgeV2InitWithParams`, which builds the protocol
/// machinery. The link is armed here and published once by [`tick`] after
/// sign-in; a second publish would produce a second `Game.launch`.
///
/// `app_starts` is how many times this launch starts the Lua app, see
/// [`AGDK_APP_STARTS`].
pub fn deliver(lib: linker::Library, url: &JoinUrl, app_starts: u32) -> Outcome {
    tracing::info!(target: "deeplink", "delivering {}", url.describe());

    // `CORDIAL_DEEPLINK_NO_TRANSLATE=1` is the control for the translation.
    let translated = if std::env::var_os("CORDIAL_DEEPLINK_NO_TRANSLATE").is_some() {
        tracing::info!(target: "deeplink", "not translating (CORDIAL_DEEPLINK_NO_TRANSLATE)");
        Translated::AsIs
    } else {
        translate(url)
    };
    let url = match &translated {
        Translated::AsIs => url,
        Translated::To { url: rewritten, dropped } => {
            tracing::debug!(target: "deeplink", "translated the desktop link to {}", rewritten.describe());
            if !dropped.is_empty() {
                // Named rather than silently discarded. A link that joins the
                // right place and behaves differently from the click is the
                // failure this line exists to explain, and the parameter that
                // explains it is always in this list.
                tracing::debug!(
                    target: "deeplink",
                    "its launcher URL also carried {}, which Cordial does not carry \
                     across",
                    dropped.join(", ")
                );
            }
            rewritten
        }
        Translated::Refused(why) => {
            tracing::warn!(target: "deeplink", "not translating this link: {why}");
            url
        }
    };

    // The engine's `FStringGameLaunchLinkURL` pattern admits `roblox://` and
    // `robloxmobile://` only, so say so now rather than fail silently.
    if url.scheme() == "roblox-player" {
        tracing::warn!(
            target: "deeplink",
            "this engine's own link pattern (FStringGameLaunchLinkURL) \
             matches roblox:// and robloxmobile:// only, so a roblox-player:// link is not \
             expected to reach an experience"
        );
    }

    if std::env::var_os("CORDIAL_DEEPLINK_PROBE").is_some() {
        probe(lib);
    }

    // `init(Context)` first. Whether it is required is not established.
    let mut any_surface = false;
    for (class, tag) in [(BASE_URL, "JNIBaseUrlProtocol"), (WEB_LOGIN, "JNIWebLoginProtocol")] {
        let sym = format!("Java_{}_init", class.replace('/', "_"));
        if let Some(f) = lib.symbol(&sym) {
            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            match unsafe { linker::game_activity::protocol_init(f, class) } {
                Ok(()) => tracing::debug!(target: "deeplink", "{tag}.init ok"),
                Err(e) => tracing::warn!(target: "deeplink", "{tag}.init failed: {e}"),
            }
        }

        let sym = format!("Java_{}_maybeHandleColdStartProtocolLaunch", class.replace('/', "_"));
        let Some(f) = lib.symbol(&sym) else {
            tracing::warn!(target: "deeplink", "{tag}.maybeHandleColdStartProtocolLaunch is not exported");
            continue;
        };
        any_surface = true;
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::cold_start_protocol_launch(f, class, url.expose()) } {
            Ok(true) => {
                tracing::debug!(target: "deeplink", "{tag} took the link");
                return Outcome::Claimed(tag);
            }
            Ok(false) => tracing::debug!(target: "deeplink", "{tag} did not claim this link"),
            Err(e) => tracing::warn!(target: "deeplink", "{tag} failed: {e}"),
        }
    }

    // Neither claimed it, so it goes on the message bus, where the engine parses
    // it. **The publish is held until the app shell has signed in**: published
    // earlier on a restored sign-in, it is dropped (#151, deep-links.md §6.4).
    // `CORDIAL_DEEPLINK_COLD_PUBLISH=1` is the control. A link with a sign-in
    // `ticket` is not held, since the ticket exists to sign in.
    let hold =
        std::env::var_os("CORDIAL_DEEPLINK_COLD_PUBLISH").is_none() && !url.parameter_names().contains(&"ticket");
    if hold {
        if lib.symbol("Java_com_roblox_universalapp_messagebus_MessageBus_publishRaw").is_some() {
            any_surface = true;
        } else {
            tracing::warn!(target: "deeplink", "MessageBus.publishRaw is not exported by this build");
        }
    } else if publish_url(lib, url, "cold start") {
        any_surface = true;
    }

    if !any_surface {
        return Outcome::NoSurface;
    }

    if hold {
        arm(lib, url, Stage::AwaitingSignIn { app_starts });
        tracing::info!(
            target: "deeplink",
            "held until the app shell has signed in; it is published then (#151)"
        );
        return Outcome::Held;
    }

    // Only reading the result back is deferred: [`tick`] reports it once
    // `APP_READY` arrives.
    arm(lib, url, Stage::Published);
    tracing::debug!(target: "deeplink", "handed to the engine; the app shell will act on it when it starts");
    Outcome::Published
}

/// The link, waiting for something to confirm the engine acted on it. Taken once,
/// so the several `APP_READY`s of one launch cannot report it several times.
static ARMED: std::sync::Mutex<Option<(linker::Library, JoinUrl, Stage)>> = std::sync::Mutex::new(None);

/// Where the armed link is. A held link published as `Game.launch` is not
/// reported afterwards: reading back our own payload proves nothing. One that
/// falls back to `Linking.detectURL` is reported a pass later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    AwaitingSignIn { app_starts: u32 },
    Published,
}

/// How many times a GameActivity launch starts the Lua app: Cordial's
/// `nativeAppBridgeStartLuaAppDM`, then the engine's `initEngine_`, which tears
/// that one down. A link published to the first app leaves the user on Home or
/// hangs the client (deep-links.md §6.5).
pub const AGDK_APP_STARTS: u32 = 2;

/// How long after a sign-in to wait for the app start that has not come. A build
/// that starts its app once would otherwise never be given the link.
const LAST_START_WITHIN: std::time::Duration = std::time::Duration::from_secs(20);

/// The engine's latest `DID_LOG_IN`. A restored session reports one too, a few
/// hundred milliseconds after the shell is up, and that late arrival is the
/// whole of #151. Each start of the app reports its own.
#[derive(Clone, Copy)]
struct SignIn {
    /// How many times the app had started by then.
    app_loads: u32,
    /// When the first sign-in of this launch came.
    since: std::time::Instant,
}

static SIGN_IN: std::sync::Mutex<Option<SignIn>> = std::sync::Mutex::new(None);

/// Called from [`crate::identity::observe_login`] on the engine's own thread,
/// so like [`on_app_ready`] it only leaves a note.
pub fn note_sign_in() {
    let app_loads = linker::game_activity::app_loads();
    let mut last = SIGN_IN.lock().expect("no other thread panics holding this");
    let since = last.map_or_else(std::time::Instant::now, |s| s.since);
    *last = Some(SignIn { app_loads, since });
}

/// Whether the app that is up now is signed in and is the one that stays.
fn link_is_due(sign_in: Option<SignIn>, app_starts: u32, now: std::time::Instant) -> bool {
    sign_in.is_some_and(|s| s.app_loads >= app_starts || now.duration_since(s.since) >= LAST_START_WITHIN)
}

/// Said once, so a profile that is not signed in at all says why it is still
/// on the landing page rather than saying nothing.
static SAID_WAITING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set by the engine's own `APP_READY`, read by the looper thread.
static APP_READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The engine's thread calls this from inside its own notification callback, so
/// it does nothing but raise a flag. Every JNI call this module makes is made
/// from the looper thread, which is where [`tick`] runs.
extern "C" fn on_app_ready(_state: *const std::ffi::c_char) {
    APP_READY.store(true, std::sync::atomic::Ordering::Release);
}

fn arm(lib: linker::Library, url: &JoinUrl, stage: Stage) {
    *ARMED.lock().expect("no other thread panics holding this") = Some((lib, url.clone(), stage));
    linker::game_activity::app_ready_set_sink(Some(on_app_ready));
}

/// Called from the looper each pass. Does nothing until the engine has reported
/// `APP_READY` and a link is waiting.
///
/// A link [`deliver`] held is published here, once; any other is only reported.
/// A second publish makes a second join attempt for one click.
pub fn tick() {
    if !APP_READY.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    let taken = ARMED.lock().expect("no other thread panics holding this").take();
    let Some((lib, url, stage)) = taken else { return };

    if let Stage::AwaitingSignIn { app_starts } = stage {
        let sign_in = *SIGN_IN.lock().expect("no other thread panics holding this");
        if !link_is_due(sign_in, app_starts, std::time::Instant::now()) {
            if sign_in.is_none() && !SAID_WAITING.swap(true, std::sync::atomic::Ordering::Relaxed) {
                tracing::info!(
                    target: "deeplink",
                    "the app shell is up and not yet signed in; the link waits for \
                     the sign-in"
                );
            }
            *ARMED.lock().expect("no other thread panics holding this") = Some((lib, url, stage));
            return;
        }
        // Only after the long wait can the user have picked a game first.
        if linker::game_activity::last_place() != 0 {
            tracing::info!(target: "deeplink", "a game was started while the link waited; the link is dropped");
            return;
        }
        // `Game.launch`, not `Linking.detectURL` again: once the shell is signed
        // in, a `detectURL` produces no launch request, while the engine's launch
        // listener answers `Game.launch` as it does a Play press (deep-links.md
        // §6.4). `CORDIAL_DEEPLINK_NO_PUBLISH` must still suppress every publish,
        // so it skips this too.
        let payload =
            std::env::var_os("CORDIAL_DEEPLINK_NO_PUBLISH").is_none().then(|| game_launch_payload(url.expose()));
        match payload {
            Some(Ok(payload)) => {
                if publish_game_launch(lib, &payload) {
                    tracing::debug!(
                        target: "deeplink",
                        "signed in; published {GAME_LAUNCH} for the place (#151)"
                    );
                    return;
                }
            }
            Some(Err(why)) => tracing::info!(
                target: "deeplink",
                "not publishing {GAME_LAUNCH} directly: {why}; publishing the link \
                 instead"
            ),
            None => {}
        }
        publish_url(lib, &url, "after sign-in");
        *ARMED.lock().expect("no other thread panics holding this") = Some((lib, url, Stage::Published));
        return;
    }

    let launched = lib
        .symbol("Java_com_roblox_universalapp_messagebus_MessageBus_getLastRaw")
        .and_then(|f| read_last(f, GAME_LAUNCH));
    // The payload names a place and carries a join attempt id the engine
    // minted, so it is diagnostic output rather than something every launch
    // should print.
    if std::env::var_os("CORDIAL_DEEPLINK_PROBE").is_some() {
        tracing::info!(target: "deeplink", "(app ready) {GAME_LAUNCH} is: {launched:?}");
    }
    if launched.is_none() && crate::game_launch::arrived() {
        tracing::info!(
            target: "deeplink",
            "the app shell asked to launch an experience; the link reached the engine \
             (Game.launch went to the app-bridge subscriber, so the bus holds no copy to read back)"
        );
        return;
    }
    match (launched, cold_start_flag(lib)) {
        (Some(_), _) => tracing::info!(
            target: "deeplink",
            "the app shell asked to launch an experience; the link reached the engine"
        ),
        (None, Some(true)) => tracing::warn!(
            target: "deeplink",
            "the engine registered a deep link, but has not asked to launch an \
             experience"
        ),
        (None, _) => tracing::warn!(
            target: "deeplink",
            "the app shell is up and nothing asked to launch an experience — this \
             link did not reach an experience. Signing in is required before a join can proceed"
        ),
    }
}

/// The `Game.launch` payload a `roblox://experiences/start` link stands for, with
/// server keys under the engine's own names (deep-links.md §5). An unknown one makes
/// the engine ignore the whole message, `gameId` included. A key with no
/// such field refuses the payload, since joining the wrong server is worse than
/// not joining. Any other path is refused too, and published as
/// `Linking.detectURL` instead.
fn game_launch_payload(url: &str) -> Result<String, String> {
    let rest = url.split_once(':').map_or("", |(_, r)| r.trim_start_matches('/'));
    let (path, query) = rest.split_once('?').ok_or("the link has no query")?;
    if !path.trim_end_matches('/').eq_ignore_ascii_case("experiences/start") {
        return Err("the link is not an experiences/start link".into());
    }
    let mut place: Option<u64> = None;
    let mut fields: Vec<(&'static str, String)> = Vec::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, raw) = pair.split_once('=').ok_or("a query key has no value")?;
        let value = percent_decode(raw)?;
        let name = match key.to_ascii_lowercase().as_str() {
            "placeid" => {
                place = Some(value.parse().map_err(|_| "placeId is not a number".to_string())?);
                continue;
            }
            "accesscode" => "accessCode",
            "linkcode" => "linkCode",
            "reservedserveraccesscode" => "reservedServerAccessCode",
            "joinattemptid" => "joinAttemptId",
            "joinattemptorigin" => "joinAttemptOrigin",
            "launchdata" => "launchData",
            "gameinstanceid" => "gameInstanceId",
            _ => return Err(format!("the link carries {key}, which Game.launch has no field for")),
        };
        fields.push((name, value));
    }
    let place = place.filter(|&p| p > 0).ok_or("the link names no place")?;
    let mut json = format!("{{\"placeId\":{place},\"referralPage\":\"DeepLink\"");
    if !fields.iter().any(|(k, _)| *k == "joinAttemptId") {
        fields.push(("joinAttemptId", join_attempt_id()?));
    }
    for (k, v) in &fields {
        json.push_str(&format!(",\"{k}\":\"{}\"", escape_json(v)));
    }
    json.push('}');
    Ok(json)
}

/// A random version-4 UUID, the shape the engine mints for a deep link's
/// `joinAttemptId` when it publishes `Game.launch` itself.
fn join_attempt_id() -> Result<String, String> {
    use std::io::Read;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .map_err(|e| format!("no randomness for a join attempt id: {e}"))?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok(format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32]))
}

/// Publish a `Game.launch` payload on the engine's bus. Returns whether the
/// bus took it, not whether anything joined; the engine's own log says that.
fn publish_game_launch(lib: linker::Library, payload: &str) -> bool {
    let Some(publish) = lib.symbol("Java_com_roblox_universalapp_messagebus_MessageBus_publishRaw") else {
        tracing::warn!(target: "deeplink", "MessageBus.publishRaw is not exported by this build");
        return false;
    };
    // SAFETY: `publish` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    match unsafe { linker::game_activity::call_static_strings(publish, BUS, &[GAME_LAUNCH, payload]) } {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(target: "deeplink", "publishing {GAME_LAUNCH} failed: {e}");
            false
        }
    }
}

/// The loaded engine, for a join click that arrives long after [`deliver`]'s own
/// `lib` is gone. A `Mutex` rather than a `OnceLock` because `Library` is `Send`
/// but not `Sync`.
static LIVE_LIB: std::sync::Mutex<Option<linker::Library>> = std::sync::Mutex::new(None);

/// Called once from `bin/load/`, alongside `cordial_runtime::webview::arm`, so
/// [`publish_hybrid_game_launch`] has an engine handle to publish through
/// whenever a live join click arrives.
pub fn arm_live(lib: linker::Library) {
    *LIVE_LIB.lock().expect("no other thread panics holding this") = Some(lib);
}

/// Whether `s` is safe to format into a `roblox://` query value: alphanumerics
/// and `-._~` only. A page-supplied value that is not is dropped, because nothing
/// here percent-encodes.
fn url_value_safe(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 256
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
}

/// The fields of a live `Roblox.Hybrid.Game.launchGame` payload that
/// [`publish_hybrid_game_launch`] carries into the join link.
pub struct HybridLaunch<'a> {
    pub place_id: &'a str,
    pub instance_id: Option<&'a str>,
    pub join_attempt_id: Option<&'a str>,
    pub join_attempt_origin: Option<&'a str>,
    pub browser_tracker_id: Option<&'a str>,
    pub access_code: Option<&'a str>,
    pub link_code: Option<&'a str>,
    pub reserved_server_access_code: Option<&'a str>,
}

/// Deliver a live `Roblox.Hybrid.Game.launchGame` interception, carrying the
/// payload the page supplied; unlike [`translate`]'s browser link it has more
/// than a place id.
///
/// `placeId` is required, digits only, at most 20. `instanceId` goes as
/// `gameInstanceId`. `browserTrackerId` is carried on trial, unconfirmed.
/// `requestType` and `isPlayTogetherGame` have no counterpart in the engine's link
/// grammar and are dropped. A field [`url_value_safe`] refuses is dropped and
/// named.
///
/// Private and reserved server codes are carried too, since a private-server Join
/// does nothing without them. **Only their names are logged, never their values.**
pub fn publish_hybrid_game_launch(launch: &HybridLaunch<'_>) -> Result<(), String> {
    let place_id = launch.place_id;
    let Some(lib) = *LIVE_LIB.lock().expect("no other thread panics holding this") else {
        return Err("no engine library armed yet for a live publish (arm_live was never called)".to_string());
    };
    if place_id.is_empty() || place_id.len() > 20 || !place_id.bytes().all(|b| b.is_ascii_digit()) {
        return Err("placeId is not a number, and Cordial will not invent one".to_string());
    }

    let (url, carried, dropped) = hybrid_launch_url(launch);
    let joined = validate(&url).map_err(|e| format!("the built link is not one Cordial takes: {e}"))?;
    tracing::debug!(target: "deeplink", "live hybrid launch: carrying {}", carried.join(", "));
    if !dropped.is_empty() {
        tracing::debug!(
            target: "deeplink",
            "live hybrid launch: dropping {} (not in the shape a URL query value \
             may safely carry unescaped)",
            dropped.join(", ")
        );
    }
    if publish_url(lib, &joined, "live hybrid launch") {
        Ok(())
    } else {
        Err("MessageBus.publishRaw is not exported by this build".to_string())
    }
}

/// The link [`publish_hybrid_game_launch`] builds, with the names it carried
/// and dropped. Split out so it can be tested without an engine.
fn hybrid_launch_url(launch: &HybridLaunch<'_>) -> (String, Vec<&'static str>, Vec<&'static str>) {
    let mut url = format!("roblox://experiences/start?placeId={}", launch.place_id);
    let mut carried = vec!["placeId"];
    let mut dropped = Vec::new();
    for (name, value) in [
        ("gameInstanceId", launch.instance_id),
        ("joinAttemptId", launch.join_attempt_id),
        ("joinAttemptOrigin", launch.join_attempt_origin),
        ("browserTrackerId", launch.browser_tracker_id),
        ("accessCode", launch.access_code),
        ("linkCode", launch.link_code),
        ("reservedServerAccessCode", launch.reserved_server_access_code),
    ] {
        match value {
            Some(v) if url_value_safe(v) => {
                url.push('&');
                url.push_str(name);
                url.push('=');
                url.push_str(v);
                carried.push(name);
            }
            Some(_) => dropped.push(name),
            None => {}
        }
    }
    (url, carried, dropped)
}

/// Put the URL on the engine's message bus. Returns whether the bus was
/// reachable, not whether the link worked: a missing `publishRaw` is a Roblox
/// update to chase, a silent bus is a link nobody claimed.
/// `CORDIAL_DEEPLINK_NO_PUBLISH=1` suppresses the publish and is the control.
fn publish_url(lib: linker::Library, url: &JoinUrl, phase: &str) -> bool {
    let Some(publish) = lib.symbol("Java_com_roblox_universalapp_messagebus_MessageBus_publishRaw") else {
        tracing::warn!(target: "deeplink", "MessageBus.publishRaw is not exported by this build");
        return false;
    };
    let last = lib.symbol("Java_com_roblox_universalapp_messagebus_MessageBus_getLastRaw");

    // Built by hand for one field, but escaped: [`validate`] admits `"` and `\`,
    // and the text comes from somebody's web page.
    let payload = format!("{{\"url\":\"{}\"}}", escape_json(url.expose()));

    let verbose = std::env::var_os("CORDIAL_DEEPLINK_PROBE").is_some();
    if verbose {
        let before = last.and_then(|f| read_last(f, GAME_LAUNCH));
        tracing::info!(target: "deeplink", "({phase}) {GAME_LAUNCH} before publishing: {before:?}");
        tracing::info!(
            target: "deeplink",
            "({phase}) isColdStartDeeplinkToGame before publishing: {:?}",
            cold_start_flag(lib)
        );
    }

    if std::env::var_os("CORDIAL_DEEPLINK_NO_PUBLISH").is_some() {
        tracing::info!(target: "deeplink", "({phase}) not publishing (CORDIAL_DEEPLINK_NO_PUBLISH)");
        return true;
    }
    // SAFETY: `publish` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    match unsafe { linker::game_activity::call_static_strings(publish, BUS, &[DETECT_URL, &payload]) } {
        Ok(()) => tracing::debug!(target: "deeplink", "({phase}) published {DETECT_URL}"),
        Err(e) => {
            tracing::warn!(target: "deeplink", "({phase}) publishing {DETECT_URL} failed: {e}");
            return false;
        }
    }
    if verbose {
        if let Some(f) = last {
            tracing::info!(
                target: "deeplink",
                "({phase}) {GAME_LAUNCH} after publishing: {:?}",
                read_last(f, GAME_LAUNCH)
            );
        }
    }
    true
}

/// `MessageBus.getLastRaw(id)` — the last payload published on a message id,
/// or `None` when there has never been one.
fn read_last(f: *mut std::ffi::c_void, id: &str) -> Option<String> {
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    match unsafe { linker::game_activity::call_static_string_ret_string(f, BUS, id) } {
        Ok(v) if v.is_empty() => None,
        Ok(v) => Some(v),
        Err(e) => {
            tracing::warn!(target: "deeplink", "getLastRaw({id}) failed: {e}");
            None
        }
    }
}

/// Escape the two printable ASCII characters that would break out of a JSON
/// string, since a URL from a web page may carry them.
fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `NativeGLInterface.isColdStartDeeplinkToGame()`, the engine's own answer to
/// whether this launch was a deep link into an experience. It only reads state.
fn cold_start_flag(lib: linker::Library) -> Option<bool> {
    let f = lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_isColdStartDeeplinkToGame")?;
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    unsafe { linker::game_activity::call_static_bare_bool(f, "com/roblox/engine/jni/NativeGLInterface") }.ok()
}

/// Read the linking protocol's message names and JSON keys out of the running
/// engine, rather than guessing them from symbol names. Diagnostic only, under
/// `CORDIAL_DEEPLINK_PROBE=1`.
fn probe(lib: linker::Library) {
    const GETTERS: [&str; 18] = [
        "getProtocolName",
        "getOpenURLId",
        "getOpenURLRequestId",
        "getOpenURLResponseId",
        "getDetectURLId",
        "getPendingURLId",
        "getRegisterURLId",
        "getIsURLRegisteredId",
        "getIsURLRegisteredRequestId",
        "getIsURLRegisteredResponseId",
        "getHandleEngineURLId",
        "getHandleLuaURLId",
        "getHandlePlatformURLId",
        "getUrlKey",
        "getMatchedUrlKey",
        "getAttributionUrlKey",
        "getIsRegisteredKey",
        "getSuccessKey",
    ];
    let prefix = format!("Java_{}_", LINKING.replace('/', "_"));
    for name in GETTERS {
        match lib.symbol(&format!("{prefix}{name}")) {
            None => tracing::info!(target: "deeplink", "{name}: not exported"),
            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            Some(f) => match unsafe { linker::game_activity::call_static_ret_string(f, LINKING) } {
                Ok(v) => tracing::info!(target: "deeplink", "{name} -> {v:?}"),
                Err(e) => tracing::info!(target: "deeplink", "{name} failed: {e}"),
            },
        }
    }
    match lib.symbol("Java_com_roblox_universalapp_experience_JNIExperienceProtocol_getLaunchId") {
        None => tracing::info!(target: "deeplink", "JNIExperienceProtocol.getLaunchId: not exported"),
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        Some(f) => match unsafe {
            linker::game_activity::call_static_ret_string(f, "com/roblox/universalapp/experience/JNIExperienceProtocol")
        } {
            Ok(v) => tracing::info!(target: "deeplink", "JNIExperienceProtocol.getLaunchId -> {v:?}"),
            Err(e) => tracing::info!(target: "deeplink", "JNIExperienceProtocol.getLaunchId failed: {e}"),
        },
    }
}

#[cfg(test)]
mod tests {

    /// Replays a launch's app loads (`L`) and sign-ins (`S`), 100 ms apart, and
    /// returns how many events had happened when the link went out.
    fn published_after(app_starts: u32, events: &str) -> Option<usize> {
        let start = std::time::Instant::now();
        let (mut app_loads, mut sign_in) = (0, None::<SignIn>);
        for (i, event) in events.chars().enumerate() {
            let now = start + std::time::Duration::from_millis(100) * i as u32;
            match event {
                'L' => app_loads += 1,
                _ => sign_in = Some(SignIn { app_loads, since: sign_in.map_or(now, |s| s.since) }),
            }
            if link_is_due(sign_in, app_starts, now) {
                return Some(i + 1);
            }
        }
        None
    }

    /// A slow start: the first app signs in before the engine replaces it. The
    /// launch that stayed on Home published to that one.
    #[test]
    fn a_link_waits_for_the_app_that_stays() {
        assert_eq!(published_after(AGDK_APP_STARTS, "LSLS"), Some(4), "the app that signed in first was replaced");
        assert_eq!(published_after(AGDK_APP_STARTS, "LLS"), Some(3), "the ordinary launch is not held longer");
        assert_eq!(published_after(AGDK_APP_STARTS, "LSL"), None, "the second app has not signed in yet");
        assert_eq!(published_after(0, "LS"), Some(2), "the Quest build starts its app once");
    }

    /// An engine that starts its app once still gets the link, late.
    #[test]
    fn a_second_start_that_never_comes_does_not_keep_the_link() {
        let since = std::time::Instant::now();
        let sign_in = Some(SignIn { app_loads: 1, since });
        assert!(!link_is_due(sign_in, AGDK_APP_STARTS, since + LAST_START_WITHIN / 2));
        assert!(link_is_due(sign_in, AGDK_APP_STARTS, since + LAST_START_WITHIN));
        assert!(!link_is_due(None, AGDK_APP_STARTS, since + LAST_START_WITHIN), "never before a sign-in");
    }

    /// A private server's Join carries its access code into the link the
    /// engine gets, and that link passes the same validation every launch
    /// does. Fake, obviously-shaped values; no real code in a test.
    #[test]
    fn a_private_server_join_carries_its_codes_and_validates() {
        let launch = HybridLaunch {
            place_id: "4924922222",
            instance_id: None,
            join_attempt_id: Some("0f0e0d0c-aaaa-bbbb-cccc-000000000001"),
            join_attempt_origin: Some("privateServerListJoin"),
            browser_tracker_id: None,
            access_code: Some("00000000-1111-2222-3333-444444444444"),
            link_code: Some("12345678901234567890"),
            reserved_server_access_code: None,
        };
        let (url, carried, dropped) = hybrid_launch_url(&launch);
        assert!(carried.contains(&"accessCode"), "carried: {carried:?}");
        assert!(carried.contains(&"linkCode"), "carried: {carried:?}");
        assert!(dropped.is_empty(), "dropped: {dropped:?}");
        assert!(url.contains("&accessCode=00000000-1111-2222-3333-444444444444"));
        assert!(validate(&url).is_ok(), "the engine-bound link must validate: {url}");
    }

    /// A value that is not safe to put in a query unescaped is dropped by
    /// name, never passed through or silently lost.
    #[test]
    fn an_unsafe_access_code_is_dropped_and_named() {
        let launch = HybridLaunch {
            place_id: "1818",
            instance_id: None,
            join_attempt_id: None,
            join_attempt_origin: None,
            browser_tracker_id: None,
            access_code: Some("a&b=c"),
            link_code: None,
            reserved_server_access_code: None,
        };
        let (url, _, dropped) = hybrid_launch_url(&launch);
        assert_eq!(dropped, vec!["accessCode"]);
        assert!(!url.contains("accessCode"));
    }
    /// **The ticket is dropped unless the setting says otherwise.**
    ///
    /// The default matters more than the feature: `gameinfo` is a live
    /// one-time credential, and a browser click must not move one because
    /// nobody thought about it.
    #[test]
    fn the_ticket_is_not_carried_by_default() {
        // `carry_ticket` caches a `OnceLock`, so this asserts the shape of the
        // decision rather than setting the variable -- a test that set it
        // would decide the answer for every other test in this binary.
        assert!(!super::carry_ticket(), "no variable set, so nothing is carried");
    }

    /// A ticket that is not ticket-shaped is dropped, and the link still works.
    /// Calls [`ticket_shaped`] so that deleting the production check fails this.
    #[test]
    fn a_ticket_with_url_syntax_in_it_cannot_add_a_parameter() {
        for bad in ["a&b=c", "x?y", "has space", "semi;colon", "hash#frag", "", "sla/sh"] {
            assert!(!super::ticket_shaped(bad), "{bad:?} must not pass the shape check");
        }
        for good in ["AbC123", "with-dash", "with.dot", "with_under", "with~tilde"] {
            assert!(super::ticket_shaped(good), "{good:?} is ticket-shaped and must pass");
        }
        assert!(!super::ticket_shaped(&"a".repeat(2049)), "a ticket has a length bound");
    }

    use super::*;

    #[test]
    fn a_place_link_becomes_the_payload_the_shell_publishes_for_a_deep_link() {
        let p = game_launch_payload("roblox://experiences/start?placeId=132239307080610").unwrap();
        let v: serde_json::Value = serde_json::from_str(&p).unwrap();
        assert_eq!(v["placeId"], 132239307080610u64);
        assert_eq!(v["referralPage"], "DeepLink");
        let id = v["joinAttemptId"].as_str().unwrap();
        assert_eq!(id.len(), 36);
        assert_eq!(&id[14..15], "4", "a version-4 uuid: {id}");
    }

    #[test]
    fn a_server_selecting_link_keeps_its_server() {
        let p = game_launch_payload(
            "roblox://experiences/start?placeId=1818&gameInstanceId=abc-123&accessCode=xyz&joinAttemptId=j1",
        )
        .unwrap();
        let v: serde_json::Value = serde_json::from_str(&p).unwrap();
        assert_eq!(v["gameInstanceId"], "abc-123");
        assert_eq!(v["accessCode"], "xyz");
        assert_eq!(v["joinAttemptId"], "j1", "a carried attempt id is not replaced");
    }

    #[test]
    fn a_key_game_launch_cannot_carry_refuses_the_payload() {
        assert!(game_launch_payload("roblox://experiences/start?placeId=1818&mystery=1").is_err());
        assert!(game_launch_payload("roblox://experiences/start?accessCode=x").is_err());
        assert!(game_launch_payload("roblox://experiences/start?placeId=0").is_err());
        assert!(game_launch_payload("roblox://navigation/game_details?placeId=1818").is_err());
    }

    /// A link of the shape the web site emits, with a place that belongs to
    /// nobody. No real account, server or access code appears in this file.
    const SAMPLE: &str = "roblox-player://placeId=1818&launchData=hello";

    #[test]
    fn accepts_both_schemes() {
        assert_eq!(validate(SAMPLE).unwrap().scheme(), "roblox-player");
        assert_eq!(validate("roblox://placeId=1818").unwrap().scheme(), "roblox");
    }

    #[test]
    fn scheme_is_case_insensitive() {
        // RFC 3986 §3.1. A browser is entitled to hand over any case, and a
        // handler that only took the lowercase one would drop real links.
        assert_eq!(validate("ROBLOX-PLAYER://placeId=1").unwrap().scheme(), "roblox-player");
    }

    #[test]
    fn rejects_other_schemes() {
        for bad in ["http://roblox.com", "file:///etc/passwd", "javascript:alert(1)"] {
            assert!(validate(bad).is_err(), "{bad} should not be accepted");
        }
    }

    #[test]
    fn rejects_a_missing_scheme() {
        assert!(validate("placeId=1818").is_err());
    }

    /// The reason the character check exists. A URL carrying a newline could
    /// otherwise write its own line into Cordial's log, and the line above it
    /// would be indistinguishable from one Cordial wrote.
    #[test]
    fn rejects_control_characters() {
        assert!(validate("roblox://placeId=1\n[deeplink] joined").is_err());
        assert!(validate("roblox://place\0id=1").is_err());
        assert!(validate("roblox://placeId=1 2").is_err());
    }

    #[test]
    fn rejects_an_overlong_url() {
        let long = format!("roblox://launchData={}", "a".repeat(MAX_LEN));
        assert!(validate(&long).is_err());
    }

    #[test]
    fn rejects_an_empty_url() {
        assert!(validate("").is_err());
    }

    /// The privacy rule, as a test rather than a comment: a description names
    /// the parameters and never their values.
    #[test]
    fn describe_never_shows_a_value() {
        let u = validate("roblox-player://placeId=1818&accessCode=SECRETVALUE").unwrap();
        let d = u.describe();
        assert!(d.contains("placeId"), "{d}");
        assert!(d.contains("accessCode"), "{d}");
        assert!(!d.contains("SECRETVALUE"), "{d}");
        assert!(!d.contains("1818"), "{d}");
        assert!(!format!("{u:?}").contains("SECRETVALUE"));
    }

    #[test]
    fn expose_returns_the_url_unchanged() {
        assert_eq!(validate(SAMPLE).unwrap().expose(), SAMPLE);
    }

    /// Without escaping, `roblox://a=","x":"` would add a field to the message
    /// going into the engine.
    #[test]
    fn a_quote_cannot_add_a_field_to_the_payload() {
        let url = validate(r#"roblox://placeId=1","evil":"yes"#).unwrap();
        let payload = format!("{{\"url\":\"{}\"}}", escape_json(url.expose()));
        assert!(!payload.contains(r#","evil":"yes""#), "{payload}");
        assert!(payload.contains(r#"\"evil\""#), "{payload}");
        assert_eq!(payload.matches("\":\"").count(), 1, "{payload}");
    }

    #[test]
    fn a_backslash_cannot_escape_the_closing_quote() {
        assert_eq!(escape_json(r"a\"), r"a\\");
    }

    /// A desktop link of the shape roblox.com's play button emits, built here
    /// rather than captured. `SYNTHETIC-NOT-A-TICKET` is not a ticket and 1818
    /// belongs to nobody; no real link, ticket or account appears in this file
    /// or anywhere else in this repository.
    fn desktop(launcher_query: &str) -> String {
        let encoded = launcher_query
            .replace('%', "%25")
            .replace(':', "%3A")
            .replace('/', "%2F")
            .replace('?', "%3F")
            .replace('&', "%26")
            .replace('=', "%3D");
        format!(
            "roblox-player:1+launchmode:play+gameinfo:SYNTHETIC-NOT-A-TICKET\
             +placelauncherurl:{encoded}+launchtime:1754179200000+browsertrackerid:1\
             +robloxLocale:en_us+gameLocale:en_us"
        )
    }

    const LAUNCHER: &str = "https://assetgame.roblox.com/game/PlaceLauncher.ashx?request=RequestGame\
         &browserTrackerId=1&placeId=1818&isPlayTogetherGame=false";

    /// A desktop payload uses `+` and `:`, and splitting only on `&` and `?` once
    /// printed the `gameinfo` ticket as a "parameter name" (deep-links.md §6.3).
    #[test]
    fn a_desktop_link_never_prints_its_ticket() {
        let u = validate(&desktop(LAUNCHER)).unwrap();
        for rendered in [u.describe(), format!("{u:?}")] {
            assert!(!rendered.contains("SYNTHETIC"), "{rendered}");
            assert!(!rendered.contains("1818"), "{rendered}");
            assert!(!rendered.contains("assetgame"), "{rendered}");
            assert!(rendered.contains("gameinfo"), "{rendered}");
            assert!(rendered.contains("placelauncherurl"), "{rendered}");
            assert!(rendered.contains("launchmode"), "{rendered}");
        }
    }

    /// A ticket may contain a `+`, so a name needs a `:` and an identifier shape,
    /// or a slice of the ticket would be printed.
    #[test]
    fn a_plus_inside_a_ticket_does_not_become_a_parameter_name() {
        let u = validate("roblox-player:1+gameinfo:AAAA+BBBB==+launchmode:play").unwrap();
        let d = u.describe();
        assert!(!d.contains("BBBB"), "{d}");
        assert!(d.contains("gameinfo") && d.contains("launchmode"), "{d}");
    }

    #[test]
    fn a_desktop_link_becomes_the_mobile_link_that_was_measured_to_work() {
        match translate(&validate(&desktop(LAUNCHER)).unwrap()) {
            Translated::To { url, dropped } => {
                assert_eq!(url.expose(), "roblox://experiences/start?placeId=1818");
                assert_eq!(url.scheme(), "roblox");
                // Named, not silently swallowed. `placeId` is carried and so is
                // absent from this list.
                assert!(dropped.contains(&"request".to_string()), "{dropped:?}");
                assert!(dropped.contains(&"browserTrackerId".to_string()), "{dropped:?}");
                assert!(!dropped.contains(&"placeId".to_string()), "{dropped:?}");
            }
            other => panic!("a plain play link should translate: {other:?}"),
        }
    }

    /// GIO turns `roblox-player:1+…` into `roblox-player:///1+…`; a link that
    /// arrives reshaped is the same link.
    #[test]
    fn a_desktop_link_reshaped_into_a_url_still_translates() {
        let reshaped = desktop(LAUNCHER).replacen("roblox-player:", "roblox-player:///", 1);
        match translate(&validate(&reshaped).unwrap()) {
            Translated::To { url, .. } => {
                assert_eq!(url.expose(), "roblox://experiences/start?placeId=1818")
            }
            other => panic!("{other:?}"),
        }
    }

    /// A link that picks a server joins *that* server, the code carried under the
    /// engine's own name.
    #[test]
    fn a_link_that_picks_a_particular_server_carries_it() {
        for (query, engine_key) in [
            ("https://x/PlaceLauncher.ashx?placeId=1818&accessCode=abc", "accessCode"),
            ("https://x/PlaceLauncher.ashx?placeId=1818&linkCode=abc", "linkCode"),
            ("https://x/PlaceLauncher.ashx?placeId=1818&gameId=abc", "gameInstanceId"),
            ("https://x/PlaceLauncher.ashx?placeId=1818&jobId=abc", "gameInstanceId"),
            ("https://x/PlaceLauncher.ashx?placeId=1818&reservedServerAccessCode=abc", "reservedServerAccessCode"),
        ] {
            match translate(&validate(&desktop(query)).unwrap()) {
                Translated::To { url, .. } => {
                    let want = format!("placeId=1818&{engine_key}=abc");
                    assert!(url.expose().contains(&want), "{query} gave {}", url.expose());
                }
                other => panic!("{query} should translate: {other:?}"),
            }
        }
    }

    /// A code that cannot be carried safely refuses the link rather than joining
    /// a different server.
    #[test]
    fn a_server_code_that_cannot_be_carried_is_refused_by_name() {
        let query = "https://x/PlaceLauncher.ashx?placeId=1818&accessCode=ab/cd";
        match translate(&validate(&desktop(query)).unwrap()) {
            Translated::Refused(why) => {
                assert!(why.contains("accesscode"), "{why}");
                assert!(!why.contains("ab/cd"), "the reason must not carry a value: {why}");
            }
            other => panic!("{query} should be refused: {other:?}"),
        }
    }

    #[test]
    fn a_launcher_url_with_no_place_id_is_refused_rather_than_invented() {
        // `RequestFollowUser` is the shape this catches without having to
        // enumerate the launcher's request kinds: it names a user, not a place.
        let l = "https://x/PlaceLauncher.ashx?request=RequestFollowUser&userId=1";
        assert!(matches!(translate(&validate(&desktop(l)).unwrap()), Translated::Refused(_)));
    }

    /// The check that makes the synthesised link safe to build by formatting.
    /// Without it a place id could carry `&` or a quote into a string that goes
    /// on to become one field of a JSON payload inside the engine.
    #[test]
    fn a_place_id_that_is_not_a_number_is_refused() {
        for bad in ["1818x", "1818%26accessCode%3Dabc", "", "9".repeat(21).as_str()] {
            let l = format!("https://x/PlaceLauncher.ashx?placeId={bad}");
            match translate(&validate(&desktop(&l)).unwrap()) {
                Translated::Refused(_) => {}
                other => panic!("placeId={bad:?} should be refused: {other:?}"),
            }
        }
    }

    #[test]
    fn a_link_that_is_not_asking_to_play_is_refused() {
        let link = desktop(LAUNCHER).replace("launchmode:play", "launchmode:edit");
        match translate(&validate(&link).unwrap()) {
            Translated::Refused(why) => assert!(why.contains("launchmode"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_desktop_link_without_a_launcher_url_is_refused() {
        let link = "roblox-player:1+launchmode:play+gameinfo:SYNTHETIC-NOT-A-TICKET";
        match translate(&validate(link).unwrap()) {
            Translated::Refused(why) => assert!(why.contains("placelauncherurl"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    /// A link already in a form the engine matches is not touched. This is what
    /// keeps the measured `roblox://` path exactly as it was.
    #[test]
    fn a_mobile_link_is_left_alone() {
        for link in [
            "roblox://experiences/start?placeId=1818",
            // A `roblox-player://` link in the query shape rather than the
            // desktop launcher's shape: not something to translate, and it still
            // gets the warning it got before.
            "roblox-player://placeId=1818",
        ] {
            assert!(matches!(translate(&validate(link).unwrap()), Translated::AsIs), "{link}");
        }
    }

    #[test]
    fn a_malformed_percent_escape_refuses_rather_than_salvages() {
        for launcher in ["https%3A%2F%2Fx%3FplaceId%3D1818%2", "https%3A%2Fx%3FplaceId%3D18%ZZ"] {
            let link = format!("roblox-player:1+launchmode:play+placelauncherurl:{launcher}");
            assert!(matches!(translate(&validate(&link).unwrap()), Translated::Refused(_)));
        }
    }

    #[test]
    fn percent_decoding_is_exact() {
        assert_eq!(percent_decode("a%3Db%26c").unwrap(), "a=b&c");
        assert_eq!(percent_decode("%25").unwrap(), "%");
        assert_eq!(percent_decode("plain").unwrap(), "plain");
        // A decoded control character would be a newline in a log line or a NUL
        // in a JNI string, and neither belongs in a link.
        assert!(percent_decode("a%0Ab").is_err());
        assert!(percent_decode("a%00b").is_err());
    }

    /// The translated link goes through the same gate as one that arrived, so
    /// the JSON payload built from it is the same shape the measured run used.
    #[test]
    fn the_translated_link_survives_the_payload_builder() {
        let Translated::To { url, .. } = translate(&validate(&desktop(LAUNCHER)).unwrap()) else {
            panic!("should translate");
        };
        let payload = format!("{{\"url\":\"{}\"}}", escape_json(url.expose()));
        assert_eq!(payload, r#"{"url":"roblox://experiences/start?placeId=1818"}"#);
    }
}
