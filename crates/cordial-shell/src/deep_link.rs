//! A `roblox-player:` or `roblox:` link the desktop handed over (registered in
//! the `.desktop` file), checked before it is believed.
//!
//! It comes from a browser, so it is hostile input: nothing builds a path or
//! shell string from it. Joins reach the child through
//! [`std::process::Command::arg`], after the optional browser-account resolver
//! has consumed the authentication ticket. Ticket stripping keeps recognised
//! desktop fields and removes unknown text inside `gameinfo` with the ticket.
//!
//! `cordial_runtime::deeplink` checks the same three things again (2048 bytes,
//! both schemes, printable ASCII), because the shell does not link the runtime
//! and the client must refuse a bad `--join-url` from anywhere. The two must
//! agree, or a launch dies after the launcher said it was joining.

use cordial_shell::i18n::noop;

/// The schemes Cordial answers for. Keep in step with `MimeType` in
/// `packaging/io.github.luohoa97.Cordial.desktop`.
pub const SCHEMES: [&str; 2] = ["roblox-player", "roblox"];

/// The longest link carried, so that a browser cannot push an unbounded string
/// into an argument vector or a label. Bytes rather than characters, to match
/// `cordial_runtime::deeplink`.
pub const MAX_LENGTH: usize = 2048;

/// Why a link was not taken. Each one is said out loud rather than swallowed:
/// a launcher that silently drops what the desktop handed it is indistinguish-
/// able from one that was never registered as the handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rejected {
    Empty,
    TooLong(usize),
    Scheme(String),
    /// Anything outside printable ASCII. A URL carries none of it unescaped,
    /// and a newline is the shape of an injection into a log line.
    NotPrintableAscii,
    /// Pasted text that is none of the forms the join box takes. The reason is
    /// a fixed string, never the pasted text: it is shown and logged, and may
    /// carry a private server code.
    NotAGameLink(&'static str),
}

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Rejected::Empty => write!(f, "an empty link"),
            Rejected::TooLong(len) => {
                write!(f, "a link of {len} bytes, over the {MAX_LENGTH} this will carry")
            }
            Rejected::Scheme(scheme) => write!(
                f,
                "the scheme {scheme:?}, and Cordial only handles {}",
                SCHEMES.map(|s| format!("{s}:")).join(" and ")
            ),
            Rejected::NotPrintableAscii => {
                write!(f, "a link with something other than printable ASCII in it")
            }
            Rejected::NotAGameLink(why) => write!(f, "{why}"),
        }
    }
}

/// Take the link unchanged, or say why not. The payload belongs to the client,
/// so nothing is normalised or re-encoded.
pub fn accept(raw: &str) -> Result<String, Rejected> {
    if raw.is_empty() {
        return Err(Rejected::Empty);
    }
    if raw.len() > MAX_LENGTH {
        return Err(Rejected::TooLong(raw.len()));
    }
    // Printable and no space, which would split the link in two further down.
    if raw.bytes().any(|b| !(0x21..=0x7e).contains(&b)) {
        return Err(Rejected::NotPrintableAscii);
    }

    let Some((scheme, _)) = raw.split_once(':') else {
        return Err(Rejected::Scheme(raw.to_string()));
    };
    // Case-insensitively, because a scheme is case-insensitive by RFC 3986 and
    // the desktop is not the only thing that will ever hand one of these over.
    let lowered = scheme.to_ascii_lowercase();
    if !SCHEMES.contains(&lowered.as_str()) {
        return Err(Rejected::Scheme(scheme.to_string()));
    }
    Ok(raw.to_string())
}

/// What the join box made of a pasted string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pasted {
    /// The link to hand the launch path, already through [`accept`].
    pub url: String,
    /// The place the link names, when this parsed it. `None` for an existing
    /// `roblox-player:` or `roblox:` link, whose payload belongs to the client,
    /// and for a share link, whose place only Roblox knows.
    pub place_id: Option<u64>,
    /// Whether a private-server code is riding on it. The code itself is a
    /// capability and is never shown, so this is all a log line may say.
    pub private_server: bool,
}

/// Turn what somebody pasted into a join the client accepts, or say why not.
/// Parsed, never fetched: a `roblox.com/games/<placeId>/...` URL becomes
/// `roblox://experiences/start?placeId=<id>[&linkCode=<code>]`, and a share
/// link the one in [`share_link`].
///
/// Every value in that output is rebuilt from a number or a short run of
/// `[A-Za-z0-9_-]`, so a paste cannot add a parameter or argument, and the
/// result still goes through [`accept`]. An existing `roblox-player:` or
/// `roblox:` link is taken as it is minus the desktop `gameinfo` ticket, a
/// credential nothing here should carry.
pub fn from_pasted(text: &str) -> Result<Pasted, Rejected> {
    let text = text.trim();
    if text.is_empty() {
        return Err(Rejected::Empty);
    }
    // Checked before any parsing, so a megabyte paste is a length and nothing
    // else. The same cap as a desktop link, because it ends up in the same
    // argument.
    if text.len() > MAX_LENGTH {
        return Err(Rejected::TooLong(text.len()));
    }
    if text.bytes().any(|b| !(0x21..=0x7e).contains(&b)) {
        return Err(Rejected::NotPrintableAscii);
    }

    if text.bytes().all(|b| b.is_ascii_digit()) {
        return finish(parse_place(text)?, None);
    }

    let lowered = text.to_ascii_lowercase();
    if SCHEMES.iter().any(|s| lowered.starts_with(&format!("{s}:"))) {
        let url = crate::browser_account::LaunchTicket::parse(text).map_or_else(|| text.to_string(), |t| t.join_url);
        return Ok(Pasted { url: accept(&url)?, place_id: None, private_server: false });
    }

    // A page URL, with or without the scheme a browser's address bar hides.
    let rest = match lowered.split_once("://") {
        Some((scheme @ ("https" | "http"), _)) => &text[scheme.len() + 3..],
        Some(_) => return Err(Rejected::NotAGameLink(NOT_A_GAME)),
        None => text,
    };
    let (authority, path_and_query) = rest.find(['/', '?', '#']).map_or((rest, ""), |i| rest.split_at(i));
    if !roblox_host(authority) {
        return Err(Rejected::NotAGameLink(NOT_A_GAME));
    }
    let path_and_query = path_and_query.split('#').next().unwrap_or("");
    let (path, query) = path_and_query.split_once('?').unwrap_or((path_and_query, ""));

    // `/games/<id>/<name>`, optionally behind a locale such as `/de/`.
    let mut segments = path.split('/').filter(|s| !s.is_empty());
    let mut first = segments.next();
    if first.is_some_and(is_locale) {
        first = segments.next();
    }
    if first.is_some_and(|s| s.eq_ignore_ascii_case("share") || s.eq_ignore_ascii_case("share-links")) {
        return match segments.next() {
            None => share_link(query),
            Some(_) => Err(Rejected::NotAGameLink(NOT_A_GAME)),
        };
    }
    if !first.is_some_and(|s| s.eq_ignore_ascii_case("games")) {
        return Err(Rejected::NotAGameLink(NOT_A_GAME));
    }
    let second = segments.next().unwrap_or("");
    if second.eq_ignore_ascii_case("start") {
        return start_link(query);
    }
    let place = parse_place(second)?;

    let code = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| key.eq_ignore_ascii_case("privateServerLinkCode"))
        .map(|(_, value)| value);
    let code = match code {
        None => None,
        Some(c) if is_code(c) => Some(c),
        Some(_) => {
            return Err(Rejected::NotAGameLink(noop(
                "the private server code in that link is not one Cordial can pass on",
            )))
        }
    };
    finish(place, code)
}

/// `/games/start?placeId=...`, the form Roblox's deep-link documentation gives.
/// What says which server is carried over, or the join would land in another one.
fn start_link(query: &str) -> Result<Pasted, Rejected> {
    let pairs = || query.split('&').filter_map(|pair| pair.split_once('='));
    let value = |name: &str| pairs().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value);
    let place = parse_place(value("placeId").unwrap_or(""))?;
    let mut url = format!("roblox://experiences/start?placeId={place}");
    let mut private_server = false;
    for name in ["linkCode", "accessCode", "gameInstanceId", "launchData"] {
        let Some(value) = value(name).filter(|v| !v.is_empty()) else { continue };
        // Launch data is percent-encoded. With no `&` in it, it stays one value.
        let data = name == "launchData";
        let fits = |b: u8| b.is_ascii_alphanumeric() || b"-_".contains(&b) || (data && b"%.~".contains(&b));
        if (!data && value.len() > MAX_LINK_CODE) || !value.bytes().all(fits) {
            return Err(Rejected::NotAGameLink(noop("that link has a value in it that Cordial cannot pass on")));
        }
        private_server |= matches!(name, "linkCode" | "accessCode");
        url.push('&');
        url.push_str(name);
        url.push('=');
        url.push_str(value);
    }
    Ok(Pasted { url: accept(&url)?, place_id: Some(place), private_server })
}

/// The share links that lead to a game, as Roblox spells them. Others go to a
/// profile or an item, which are not something to join.
const SHARE_TYPES: [&str; 3] = ["Server", "ExperienceInvite", "ExperienceDetails"];

/// `/share?code=<code>&type=<type>`, as the link roblox.com itself redirects it
/// to. The engine asks Roblox what the code stands for.
fn share_link(query: &str) -> Result<Pasted, Rejected> {
    let value = |name: &str| {
        let mut pairs = query.split('&').filter_map(|pair| pair.split_once('='));
        pairs.find(|(key, _)| key.eq_ignore_ascii_case(name)).map_or("", |(_, value)| value)
    };
    let Some(kind) = SHARE_TYPES.into_iter().find(|kind| kind.eq_ignore_ascii_case(value("type"))) else {
        return Err(Rejected::NotAGameLink(noop("that share link does not say it is for a game or a private server")));
    };
    let code = value("code");
    if !is_code(code) {
        return Err(Rejected::NotAGameLink(noop("the code in that share link is not one Cordial can pass on")));
    }
    let url = format!("roblox://navigation/share_links?code={code}&type={kind}");
    Ok(Pasted { url: accept(&url)?, place_id: None, private_server: kind == "Server" })
}

const NOT_A_GAME: &str = noop("that is not a roblox.com game link, a roblox-player: link or a place ID");

/// Private server link codes are a long run of digits in practice; the cap is a
/// bound on what is willing to be put in an argument, not Roblox's format.
const MAX_LINK_CODE: usize = 128;

fn is_code(code: &str) -> bool {
    (1..=MAX_LINK_CODE).contains(&code.len())
        && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn parse_place(digits: &str) -> Result<u64, Rejected> {
    digits
        .parse::<u64>()
        .ok()
        .filter(|&n| n > 0 && digits.bytes().all(|b| b.is_ascii_digit()))
        .ok_or(Rejected::NotAGameLink(noop("that link has no usable place ID in it")))
}

fn finish(place: u64, code: Option<&str>) -> Result<Pasted, Rejected> {
    let mut url = format!("roblox://experiences/start?placeId={place}");
    if let Some(code) = code {
        url.push_str("&linkCode=");
        url.push_str(code);
    }
    Ok(Pasted { url: accept(&url)?, place_id: Some(place), private_server: code.is_some() })
}

/// `roblox.com` or a subdomain, with no port or credentials, so neither
/// `roblox.com@elsewhere` nor `roblox.com.elsewhere` passes.
fn roblox_host(authority: &str) -> bool {
    let host = authority.to_ascii_lowercase();
    let labels_ok =
        |h: &str| h.split('.').all(|l| !l.is_empty() && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    labels_ok(&host) && (host == "roblox.com" || host.ends_with(".roblox.com"))
}

/// A path locale: `de`, `pt-br`.
fn is_locale(segment: &str) -> bool {
    let b = segment.as_bytes();
    matches!(b.len(), 2 | 5)
        && b[..2].iter().all(u8::is_ascii_alphabetic)
        && (b.len() == 2 || (b[2] == b'-' && b[3..].iter().all(u8::is_ascii_alphabetic)))
}

/// A short form of the link for the queued-join banner.
pub fn summarise(url: &str) -> String {
    // The scheme and deliberately nothing after it: any prefix shows part of
    // the one-time auth ticket, and a slice of the ticket can look like a
    // parameter name.
    match url.split_once(':') {
        Some((scheme, _)) => format!("{scheme}:"),
        None => String::new(),
    }
}

/// The link as the quoted command line may show it: only the place, rebuilt
/// from the number, because "Copy details" would otherwise paste a private
/// server code or a ticket. The note goes on its own line so the command above
/// can still be pasted into a terminal.
pub fn quotable(url: &str) -> String {
    let plain = percent_encoding::percent_decode_str(url).decode_utf8_lossy();
    // Every form the place comes in: a query, a browser's encoded
    // `placelauncherurl`, and `roblox-player://placeId=1818/launchmode:play`.
    let place = plain
        .split(['?', '&', '+', '/', ':', '#'])
        .filter_map(|part| part.split_once('='))
        .find(|(key, _)| key.eq_ignore_ascii_case("placeId"))
        .and_then(|(_, value)| parse_place(value).ok());
    let Some(place) = place else {
        return "\n(The link it was started with is left out, because it can be private.)".into();
    };
    let shown = format!("roblox://experiences/start?placeId={place}");
    // Quoted, because `?` is a pattern to a shell.
    let note = if shown == url { "" } else { "\n(The rest of the link is left out, because it can be private.)" };
    format!(" --join-url '{shown}'{note}")
}

#[cfg(test)]
mod tests;
