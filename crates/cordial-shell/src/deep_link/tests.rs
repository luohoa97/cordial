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
    // Regression test for a leaked credential: a 64-character truncation
    // showed 24 characters of the one-time ticket. It asserts on the
    // ticket, not the format, so a richer banner is allowed.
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
    // It arrives from a browser click: no `file:` or `javascript:` may
    // reach the client's argv.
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
    // `cordial_runtime::deeplink` demands printable ASCII too, and the two
    // must agree.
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
    // Why `main.rs` reads `argv` and not the `GFile`s of the `open` signal:
    // some glib versions rewrite these as URLs, `parse_name()` included,
    // adding a trailing `/` or turning `roblox-player:1+...` into
    // `roblox-player:///1+...`.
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
        from_pasted("https://www.roblox.com/games/1818/Crossroads?privateServerLinkCode=12345678901234567890").unwrap();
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

#[test]
fn the_documented_start_link_joins_the_server_it_names() {
    let pasted = |text| from_pasted(text).unwrap_or_else(|e| panic!("{text:?} was refused: {e}"));
    let got = pasted("https://www.roblox.com/games/start?placeId=6900305353&launchData=%7B%22a%22%3A%202%7D");
    assert_eq!(got.url, "roblox://experiences/start?placeId=6900305353&launchData=%7B%22a%22%3A%202%7D");
    assert_eq!(got.place_id, Some(6900305353));
    assert!(!got.private_server);

    let got = pasted("roblox.com/games/start?gameInstanceId=ab-12&placeid=1818&linkCode=99");
    assert_eq!(got.url, "roblox://experiences/start?placeId=1818&linkCode=99&gameInstanceId=ab-12");
    assert!(got.private_server);
    assert!(pasted("roblox.com/games/start?placeId=1818&accessCode=ab-12").private_server);

    for bad in ["placeId=x", "userId=1", "placeId=1&accessCode=a.b", "placeId=1&launchData=a=b"] {
        let text = format!("https://www.roblox.com/games/start?{bad}");
        assert!(matches!(from_pasted(&text), Err(Rejected::NotAGameLink(_))), "{text}");
    }
}

#[test]
fn a_share_link_becomes_the_one_roblox_redirects_it_to() {
    let code = "0123456789abcdef0123456789abcdef";
    for (page, kind, private) in [
        ("https://www.roblox.com/share?code=CODE&type=Server", "Server", true),
        ("https://www.roblox.com/share-links?code=CODE&type=Server", "Server", true),
        ("roblox.com/de/Share/?TYPE=server&stamp=17&Code=CODE#x", "Server", true),
        ("https://www.roblox.com/share?code=CODE&type=ExperienceInvite", "ExperienceInvite", false),
        (
            "https://www.roblox.com/share?code=CODE&type=ExperienceDetails&stamp=1784206169036",
            "ExperienceDetails",
            false,
        ),
    ] {
        let got = from_pasted(&page.replace("CODE", code)).unwrap_or_else(|e| panic!("{page:?}: {e}"));
        assert_eq!(got.url, format!("roblox://navigation/share_links?code={code}&type={kind}"), "{page}");
        assert_eq!((got.place_id, got.private_server), (None, private), "{page}");
    }
}

#[test]
fn a_share_link_that_is_not_to_a_game_or_has_an_odd_code_is_refused() {
    let long = format!("share?type=Server&code={}", "a".repeat(MAX_LINK_CODE + 1));
    for page in [
        "share",
        "share?code=S3CRET",
        "share?type=Server",
        "share?code=&type=Server",
        "share?code=S3CRET&type=Profile",
        "share?code=S3CRET&type=Server%26x%3D1",
        "share?code=S3CRET%26placeId%3D1&type=Server",
        "share?code=S3CRET?a=1&type=Server",
        "share?code=S3CRET/../x&type=Server",
        "share/S3CRET?code=S3CRET&type=Server",
        "shared?code=S3CRET&type=Server",
        &long,
    ] {
        match from_pasted(&format!("https://www.roblox.com/{page}")) {
            Err(why @ Rejected::NotAGameLink(_)) => assert!(!why.to_string().contains("S3CRET"), "{why}"),
            other => panic!("{page:?} was not refused: {other:?}"),
        }
    }
    assert!(from_pasted("https://evil.example/share?code=S3CRET&type=Server").is_err());
}
