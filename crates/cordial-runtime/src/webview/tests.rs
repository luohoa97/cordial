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
