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
/// **The ticket is dropped unless asked for.**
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

#[test]
fn a_share_link_is_a_page_and_a_place_link_is_not() {
    for (url, page) in [
        ("roblox://navigation/share_links?code=ab&type=Server", true),
        ("roblox:///navigation/home", true),
        ("roblox://experiences/start?placeId=1818", false),
        ("roblox://placeId=1818", false),
    ] {
        assert_eq!(opens_a_page(&validate(url).unwrap()), page, "{url}");
    }
}
