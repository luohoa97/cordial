//! A `roblox-player://` link the desktop handed over, checked before it is
//! believed.
//!
//! Cordial registers for `roblox-player:` and `roblox:` in
//! `packaging/io.github.luohoa97.Cordial.desktop`. The string comes from a
//! browser acting on a click, so it is hostile input: nothing builds a path from
//! it or interpolates it into a shell string. Joins reach the child through
//! [`std::process::Command::arg`]. The optional browser-account resolver
//! extracts and consumes the authentication ticket before that handoff.
//!
//! Acceptance checks the scheme, length and printable bytes. Account routing
//! recognises a narrower desktop grammar separately. Ticket stripping preserves
//! recognised desktop fields; unknown field-like text inside `gameinfo` is
//! removed with the ticket rather than forwarded as a possible credential suffix.
//!
//! **`cordial_runtime::deeplink` checks the same three things again**, on
//! purpose: the shell does not link the runtime, and the client must refuse a
//! bad `--join-url` whatever started it. The two must not disagree, or a launch
//! dies after the launcher said it was joining: 2048 bytes, the same pair of
//! schemes and printable ASCII in both.

/// The schemes Cordial answers for.
///
/// **These have to stay in step with `MimeType` in
/// `packaging/io.github.luohoa97.Cordial.desktop`.** A scheme registered there and
/// missing here is a link the desktop hands over and the shell throws away with
/// a line on a stdout nobody is reading; the reverse is a scheme nothing will
/// ever deliver.
pub const SCHEMES: [&str; 2] = ["roblox-player", "roblox"];

/// The longest link that will be carried, in bytes.
///
/// Not a protocol limit — Roblox's own links are a couple of hundred bytes — but
/// the cap that stops an unbounded string from a browser becoming an argument
/// vector or a `GtkLabel` that has to be laid out. 2048 is the conventional URL
/// ceiling and is an order of magnitude past anything real that has been seen
/// here. **Bytes rather than characters, because `cordial_runtime::deeplink`
/// counts bytes**, and a link one side takes and the other refuses is the worst
/// of the three possible arrangements.
pub const MAX_LENGTH: usize = 2048;

/// Why a link was not taken. Each one is said out loud rather than swallowed:
/// a launcher that silently drops what the desktop handed it is indistinguish-
/// able from one that was never registered as the handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rejected {
    Empty,
    TooLong(usize),
    Scheme(String),
    /// Anything outside printable ASCII: control characters, spaces, newlines,
    /// or bytes past 0x7e. A URL carries none of them unescaped, and a newline
    /// in something that ends up in a log line or an argument list is the shape
    /// of an injection attempt rather than of a mistyped link.
    NotPrintableAscii,
    /// Pasted text that is none of the forms the join box takes. The reason is a
    /// fixed string and never the pasted text, because the message is shown in a
    /// toast and logged, and a refused paste is as likely to carry a private
    /// server code as an accepted one.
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

/// Take the link, or say why not.
///
/// Returns the string exactly as it arrived when it passes. Nothing is
/// normalised, lowercased or re-encoded: the payload after the scheme belongs to
/// the client, and a launcher that rewrote it would be changing the join it was
/// asked to perform.
pub fn accept(raw: &str) -> Result<String, Rejected> {
    if raw.is_empty() {
        return Err(Rejected::Empty);
    }
    if raw.len() > MAX_LENGTH {
        return Err(Rejected::TooLong(raw.len()));
    }
    // 0x21 to 0x7e: everything printable and no space. A space is not a
    // character a URL carries unescaped, so there is no reason to allow one and
    // one good reason not to — it is the character that would split this into
    // two of something further down.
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
    /// `roblox-player:` or `roblox:` link, whose payload belongs to the client.
    pub place_id: Option<u64>,
    /// Whether a private-server code is riding on it. The code itself is a
    /// capability and is never shown, so this is all a log line may say.
    pub private_server: bool,
}

/// Turn what somebody pasted into the join the client already accepts, or say
/// why not.
///
/// **Parsed, never fetched.** A `roblox.com/games/<placeId>/...` page URL is read
/// for its place ID and any `privateServerLinkCode` and becomes
/// `roblox://experiences/start?placeId=<id>[&linkCode=<code>]`, which
/// `cordial_runtime::deeplink` and `cordial-rosemary::acceptable_join_url` take.
///
/// Every value that reaches the output is re-built from a number or a short run
/// of `[A-Za-z0-9_-]`, never copied from the paste, so nothing pasted can add a
/// query parameter or an argument. The result still goes through [`accept`].
///
/// An existing `roblox-player:` or `roblox:` link is taken as it is, minus a
/// desktop launch ticket (`gameinfo`): a pasted link is stale or somebody
/// else's, and the ticket is a credential nothing here should carry.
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
    if !first.is_some_and(|s| s.eq_ignore_ascii_case("games")) {
        return Err(Rejected::NotAGameLink(NOT_A_GAME));
    }
    let place = parse_place(segments.next().unwrap_or(""))?;

    let code = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| key.eq_ignore_ascii_case("privateServerLinkCode"))
        .map(|(_, value)| value);
    let code = match code {
        None => None,
        Some(c)
            if (1..=MAX_LINK_CODE).contains(&c.len())
                && c.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') =>
        {
            Some(c)
        }
        Some(_) => {
            return Err(Rejected::NotAGameLink("the private server code in that link is not one Cordial can pass on"))
        }
    };
    finish(place, code)
}

const NOT_A_GAME: &str = "that is not a roblox.com game link, a roblox-player: link or a place ID";

/// Private server link codes are a long run of digits in practice; the cap is a
/// bound on what is willing to be put in an argument, not Roblox's format.
const MAX_LINK_CODE: usize = 128;

fn parse_place(digits: &str) -> Result<u64, Rejected> {
    digits
        .parse::<u64>()
        .ok()
        .filter(|&n| n > 0 && digits.bytes().all(|b| b.is_ascii_digit()))
        .ok_or(Rejected::NotAGameLink("that link has no usable place ID in it"))
}

fn finish(place: u64, code: Option<&str>) -> Result<Pasted, Rejected> {
    let mut url = format!("roblox://experiences/start?placeId={place}");
    if let Some(code) = code {
        url.push_str("&linkCode=");
        url.push_str(code);
    }
    Ok(Pasted { url: accept(&url)?, place_id: Some(place), private_server: code.is_some() })
}

/// `roblox.com` or one of its subdomains (`www`, `web`, a regional one), and
/// nothing with a port or credentials. `roblox.com@elsewhere` and
/// `roblox.com.elsewhere` both fail here, which matters little for a link that
/// is never fetched and a great deal for what a user is told they are joining.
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

/// A short form for the banner: enough to recognise the link by, and no more.
///
/// The launcher shows a queued join so that a click on a website is visibly
/// waiting rather than apparently ignored. What it must not do is stretch the
/// window to whatever length Roblox's payload happens to be this year.
pub fn summarise(url: &str) -> String {
    // The scheme, and **deliberately nothing after it**. A length-bounded prefix
    // puts part of the one-time auth ticket on screen, and printing parameter
    // names means parsing a format Roblox owns, where a `+` inside a ticket can
    // make a slice of the secret look like a name.
    match url.split_once(':') {
        Some((scheme, _)) => format!("{scheme}:"),
        None => String::new(),
    }
}

/// The link as the quoted command line may show it: the place it joins, rebuilt
/// from the number, and nothing else out of it.
///
/// The crash page shows that command and "Copy details" copies it, so a private
/// server's code, or a launch ticket nobody consumed, went wherever the crash
/// was pasted. Only what is known to be public is kept, because Roblox can add
/// a parameter at any time. The note is on a line of its own so that the
/// command above it can still be pasted into a terminal.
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
mod tests {
    use super::*;

    #[test]
    fn a_quoted_link_keeps_the_place_and_nothing_private() {
        for (url, place) in [
            ("roblox://experiences/start?placeId=1818&linkCode=S3CRET", Some("1818")),
            ("roblox://experiences/start?accessCode=S3CRET&placeId=1818", Some("1818")),
            ("roblox-player://placeId=1818/launchmode:play+gameinfo:S3CRET", Some("1818")),
            (
                "roblox-player:1+launchmode:play+gameinfo:S3CRET+placelauncherurl:https%3A%2F%2Fx%2FPlaceLauncher.ashx\
                 %3Frequest%3DRequestPrivateGame%26placeId%3D1818%26accessCode%3DS3CRET%26linkCode%3DS3CRET",
                Some("1818"),
            ),
            ("roblox://navigation/share_links?code=S3CRET&type=Server", None),
            ("roblox://experiences/start?placeId=S3CRET", None),
        ] {
            let shown = quotable(url);
            assert!(!shown.contains("S3CRET"), "{shown}");
            assert!(shown.contains("left out"), "it must say so: {shown}");
            match place {
                // Alone on its line, so that the command can be pasted.
                Some(p) => assert!(
                    shown.starts_with(&format!(" --join-url 'roblox://experiences/start?placeId={p}'\n")),
                    "{shown}"
                ),
                None => assert!(!shown.contains("--join-url"), "{shown}"),
            }
        }
        // A link with nothing private in it is quoted whole, with no note.
        assert_eq!(
            quotable("roblox://experiences/start?placeId=1818"),
            " --join-url 'roblox://experiences/start?placeId=1818'"
        );
    }

    #[test]
    fn the_banner_cannot_show_any_part_of_the_auth_ticket() {
        // This is a regression test for a live credential leak that shipped.
        // summarise() truncated to 64 characters, and
        // `roblox-player:1+launchmode:play+gameinfo:` is 40 of them, so the
        // banner displayed 24 characters of a one-time auth ticket -- under a
        // doc comment claiming the payload was the client's business.
        //
        // The assertion is deliberately about the ticket rather than about the
        // output format: a later change may well want a richer banner, and this
        // must fail if that change reintroduces any of the secret.
        let ticket = "SUPERSECRETTICKETVALUE0123456789ABCDEFGHIJKLMNOP";
        let url = format!("roblox-player:1+launchmode:play+gameinfo:{ticket}+placelauncherurl:https%3A%2F%2Fx");
        let shown = summarise(&url);
        for n in [4, 8, 16] {
            assert!(!shown.contains(&ticket[..n]), "summarise leaked {n} characters of the ticket: {shown}");
        }
        assert!(!shown.contains("placelauncherurl"), "{shown}");
    }

    #[test]
    fn both_registered_schemes_are_taken_and_the_payload_is_left_alone() {
        // The payload is the client's to parse. Roblox's own links carry
        // placeId, launchmode and a ticket, and a launcher that normalised any
        // of that would be changing which game it was asked to join.
        let url = "roblox-player://placeId=1818/launchmode:play+gameinfo:AAAA";
        assert_eq!(accept(url).unwrap(), url);
        assert_eq!(accept("roblox://navigation/home").unwrap(), "roblox://navigation/home");
        // A scheme is case-insensitive, and a browser is not the only thing
        // that will ever hand one of these over.
        assert!(accept("Roblox-Player://placeId=1").is_ok());
    }

    #[test]
    fn anything_that_is_not_one_of_the_two_schemes_is_refused() {
        // This arrives from a browser click, so the refusals are the security
        // half: a `file:` or a `javascript:` reaching the client's argv because
        // the shell only checked that something was there is the failure this
        // function exists for.
        for hostile in [
            "file:///etc/passwd",
            "http://example.invalid/base.apk",
            "javascript:alert(1)",
            "roblox-studio://placeId=1",
            "/etc/passwd",
            "--lib-dir",
        ] {
            assert!(matches!(accept(hostile), Err(Rejected::Scheme(_))), "{hostile} was accepted");
        }
        assert_eq!(accept(""), Err(Rejected::Empty));
    }

    #[test]
    fn a_link_with_a_newline_or_a_space_in_it_is_refused_rather_than_carried() {
        // A URL carries none of these unescaped. Something that does is either
        // mangled or is trying to become two of something further down —
        // a second argument, a second log line — and neither is worth carrying.
        assert_eq!(accept("roblox-player://a\nb"), Err(Rejected::NotPrintableAscii));
        assert_eq!(accept("roblox-player://a b"), Err(Rejected::NotPrintableAscii));
        assert_eq!(accept("roblox-player://a\0b"), Err(Rejected::NotPrintableAscii));
        // Non-ASCII too, and this one is not about hostility: it is what keeps
        // this agreeing with `cordial_runtime::deeplink`, which counts bytes and
        // demands printable ASCII. A link the launcher took and the client
        // refused would fail after the user had been told it was joining.
        assert_eq!(accept("roblox-player://caf\u{e9}"), Err(Rejected::NotPrintableAscii));
    }

    #[test]
    fn an_unbounded_link_is_capped_and_the_refusal_says_by_how_much() {
        let long = format!("roblox-player://{}", "a".repeat(MAX_LENGTH));
        match accept(&long) {
            Err(Rejected::TooLong(len)) => assert!(len > MAX_LENGTH, "{len}"),
            other => panic!("a link past the cap must be refused: {other:?}"),
        }
        // And the boundary is not off by one: exactly the cap is carried.
        let exact = format!("roblox-player://{}", "a".repeat(MAX_LENGTH - "roblox-player://".len()));
        assert_eq!(exact.len(), MAX_LENGTH);
        assert!(accept(&exact).is_ok());
    }

    #[test]
    fn the_refusal_names_the_schemes_cordial_does_handle() {
        // Somebody meeting this in a terminal has to be able to tell a link
        // Cordial declined from a Cordial that was never registered as the
        // handler at all.
        let message = accept("http://example.invalid").unwrap_err().to_string();
        assert!(message.contains("roblox-player:"), "{message}");
        assert!(message.contains("roblox:"), "{message}");
    }

    #[test]
    fn gio_reshapes_a_roblox_link_and_is_therefore_not_where_the_string_comes_from() {
        // **Why `main.rs` reads `argv` and not the `GFile`s of the `open`
        // signal**: some glib versions parse these as URLs and rewrite them.
        //
        //   roblox-player://placeId=1818&launchData=hello%20there
        //     -> roblox-player://placeId=1818&launchData=hello%20there/
        //   roblox-player:1+launchmode:play+gameinfo:AAA
        //     -> roblox-player:///1+launchmode:play+gameinfo:AAA
        //
        // `parse_name()` gives the same string.
        use libadwaita::gtk::gio;
        use libadwaita::gtk::prelude::*;

        // Whether GIO reshapes this depends on the glib version (CI's container
        // does not), so that is reported rather than asserted. What is asserted
        // below holds either way.
        let opaque = "roblox-player:1+launchmode:play+gameinfo:AAA";
        let through_gio = gio::File::for_commandline_arg(opaque);
        if through_gio.uri() == opaque {
            eprintln!(
                "[deep_link] note: this glib leaves `{opaque}` untouched through \
                 GFile::uri. It reshaped it when the argv route was chosen; the \
                 route is correct either way and this is only worth knowing."
            );
        } else {
            assert_eq!(through_gio.uri(), "roblox-player:///1+launchmode:play+gameinfo:AAA");
            assert_eq!(through_gio.parse_name(), through_gio.uri());
        }

        // And the raw string is carried untouched, which is the whole point of
        // the route that replaced it.
        assert_eq!(accept(opaque).unwrap(), opaque);
    }

    #[test]
    fn the_banner_text_cannot_stretch_the_window() {
        let long = format!("roblox-player://{}", "a".repeat(500));
        let short = summarise(&long);
        assert_eq!(short, "roblox-player:", "{short}");
        assert_eq!(summarise("roblox://home"), "roblox:");
    }

    fn pasted(text: &str) -> String {
        from_pasted(text).unwrap_or_else(|e| panic!("{text:?} was refused: {e}")).url
    }

    #[test]
    fn a_game_page_url_becomes_the_place_it_names() {
        let want = "roblox://experiences/start?placeId=1818";
        for url in [
            "https://www.roblox.com/games/1818/Crossroads",
            "https://roblox.com/games/1818/Crossroads",
            "http://www.roblox.com/games/1818",
            "https://www.roblox.com/games/1818/",
            "https://web.roblox.com/games/1818/x",
            "https://de.roblox.com/games/1818/x",
            "https://www.roblox.com/de/games/1818/x",
            "https://www.roblox.com/pt-br/games/1818/x",
            "https://WWW.Roblox.COM/Games/1818/x?refPageId=abc&gameSearchType=1#details",
            "www.roblox.com/games/1818/x",
            "  https://www.roblox.com/games/1818/x\n",
        ] {
            let got = from_pasted(url).unwrap_or_else(|e| panic!("{url:?}: {e}"));
            assert_eq!(got.url, want, "{url}");
            assert_eq!(got.place_id, Some(1818));
            assert!(!got.private_server);
        }
    }

    #[test]
    fn a_private_server_link_carries_its_code_under_the_engines_name() {
        let got =
            from_pasted("https://www.roblox.com/games/1818/Crossroads?privateServerLinkCode=12345678901234567890")
                .unwrap();
        assert_eq!(got.url, "roblox://experiences/start?placeId=1818&linkCode=12345678901234567890");
        assert!(got.private_server);
        // Among other parameters, in any position, and the other parameters are
        // not carried: nothing pasted may add a key to the join.
        assert_eq!(
            pasted("https://www.roblox.com/games/7/x?a=1&privateServerLinkCode=abc-_9&joinAttemptId=z#f"),
            "roblox://experiences/start?placeId=7&linkCode=abc-_9"
        );
    }

    #[test]
    fn a_bare_place_id_is_a_join() {
        assert_eq!(pasted("1818"), "roblox://experiences/start?placeId=1818");
        assert_eq!(pasted(" 1818 \n"), "roblox://experiences/start?placeId=1818");
        assert_eq!(from_pasted("1818").unwrap().place_id, Some(1818));
    }

    #[test]
    fn an_existing_roblox_link_is_taken_as_it_is() {
        for url in [
            "roblox://experiences/start?placeId=1818",
            "roblox://experiences/start?placeId=1818&linkCode=99",
            "roblox-player://placeId=1818",
            "Roblox-Player:1+launchmode:play+placelauncherurl:https%3A%2F%2Fx%3FplaceId%3D1818",
        ] {
            assert_eq!(pasted(url), url);
        }
    }

    #[test]
    fn a_pasted_desktop_link_loses_its_launch_ticket() {
        // A pasted link is stale or somebody else's; the ticket in it is a
        // credential and the join box never needed it.
        let url = pasted(
            "roblox-player:1+launchmode:play+gameinfo:SUPERSECRETTICKET+launchtime:1+placelauncherurl:https%3A%2F%2Fx",
        );
        assert!(!url.contains("SUPERSECRETTICKET"), "{url}");
        assert!(url.starts_with("roblox-player:1+launchmode:play"), "{url}");
    }

    #[test]
    fn what_is_not_a_roblox_game_is_refused_with_a_reason_that_quotes_nothing() {
        for hostile in [
            "https://evil.example/games/1818/x",
            "https://roblox.com.evil.example/games/1818/x",
            "https://evilroblox.com/games/1818/x",
            "https://roblox.com@evil.example/games/1818/x",
            "https://www.roblox.com:8080/games/1818/x",
            "https://www.roblox.com/users/1818/profile",
            "https://www.roblox.com/games/notanumber/x",
            "https://www.roblox.com/games/0/x",
            "https://www.roblox.com/games/99999999999999999999999/x",
            "https://www.roblox.com/games/1818/x?privateServerLinkCode=a%20b",
            "https://www.roblox.com/games/1818/x?privateServerLinkCode=",
            "ftp://www.roblox.com/games/1818/x",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "--lib-dir",
            "-1818",
            "18 18",
            "abc",
            "0",
            "roblox-studio://placeId=1",
        ] {
            match from_pasted(hostile) {
                Err(Rejected::NotAGameLink(_) | Rejected::NotPrintableAscii | Rejected::Scheme(_)) => {}
                other => panic!("{hostile:?} was not refused: {other:?}"),
            }
        }
        // And what a refusal says is a fixed sentence, whatever was pasted.
        let why = from_pasted("https://evil.example/?privateServerLinkCode=SECRET").unwrap_err();
        assert!(!why.to_string().contains("SECRET"), "{why}");
    }

    #[test]
    fn empty_oversized_and_multi_line_pastes_are_refused() {
        assert_eq!(from_pasted(""), Err(Rejected::Empty));
        assert_eq!(from_pasted("  \n\t "), Err(Rejected::Empty));
        let long = format!("https://www.roblox.com/games/1818/{}", "a".repeat(MAX_LENGTH));
        assert!(matches!(from_pasted(&long), Err(Rejected::TooLong(n)) if n > MAX_LENGTH));
        assert_eq!(from_pasted(&"1".repeat(MAX_LENGTH + 1)), Err(Rejected::TooLong(MAX_LENGTH + 1)));
        // Two links, or a link and a command, are not one link.
        assert_eq!(
            from_pasted("https://www.roblox.com/games/1818/x\nhttps://www.roblox.com/games/2/x"),
            Err(Rejected::NotPrintableAscii)
        );
        assert_eq!(from_pasted("1818; rm -rf ~"), Err(Rejected::NotPrintableAscii));
        assert_eq!(from_pasted("https://www.roblox.com/games/1818/caf\u{e9}"), Err(Rejected::NotPrintableAscii));
        // Nothing pasted can put a character into the join that the join does
        // not already allow.
        assert!(matches!(from_pasted("1818&placeId=2"), Err(Rejected::NotAGameLink(_))));
    }

    #[test]
    fn every_conversion_passes_the_check_a_desktop_link_gets() {
        for text in ["1818", "https://www.roblox.com/games/1818/x?privateServerLinkCode=42"] {
            let url = pasted(text);
            assert_eq!(accept(&url).as_deref(), Ok(url.as_str()));
        }
    }
}
