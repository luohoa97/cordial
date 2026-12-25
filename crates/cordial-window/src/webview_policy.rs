//! What the in-experience web window may load, and which pages may talk to the
//! engine.
//!
//! Derived from mocktail's `webview_helper_policy.cc`, Copyright 2026
//! komaruworld, Apache-2.0; see `NOTICE` and `third_party/mocktail-webview/`.
//! Apache-2.0 section 4(b): this file is a modified derivation, rewritten in Rust
//! against `glib::Uri`, and the two rules below are theirs.
//!
//! They are separate. May a page be loaded (HTTPS, a real host, the default
//! port, no userinfo)? May it use the privileged bridge (loadable *and* a Roblox
//! host)? A payment or identity provider renders and must not be able to ask the
//! engine for anything. The userinfo rule matters because
//! `https://www.roblox.com@evil.example/` reads as Roblox and its host is
//! `evil.example`.
//!
//! No WebKit here, so the part that has to be right is tested without a browser.
//! `glib` comes through `gtk4`'s re-export, so GObject types are registered once.

/// The domain whose pages may use the privileged bridge.
const ROBLOX_ROOT: &str = "roblox.com";

/// What the policy decided about one URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UriPolicy {
    /// May be navigated to.
    pub allowed: bool,
    /// May additionally use the privileged engine bridge.
    pub privileged_bridge_allowed: bool,
    /// For logging. `"invalid"` when the URI did not parse.
    pub scheme: String,
    /// For logging. `"none"` when there was no host.
    pub host: String,
}

impl UriPolicy {
    /// The refusal every failure path returns, so a new field cannot default to
    /// permissive on one early return.
    fn refused() -> Self {
        UriPolicy { allowed: false, privileged_bridge_allowed: false, scheme: "invalid".into(), host: "none".into() }
    }
}

/// Whether `host` is `roblox.com` or a subdomain. The dot check matters: a bare
/// suffix test would hand the bridge to `notroblox.com`, which anyone can
/// register.
fn is_roblox_host(host: &str) -> bool {
    let Some(rest) = host.len().checked_sub(ROBLOX_ROOT.len()).map(|i| (i, &host[i..])) else {
        return false;
    };
    let (prefix_len, suffix) = rest;
    if !suffix.eq_ignore_ascii_case(ROBLOX_ROOT) {
        return false;
    }
    prefix_len == 0 || host.as_bytes()[prefix_len - 1] == b'.'
}

/// Decide what `uri` may do.
///
/// `about:blank` and `about:srcdoc` (with any query or fragment) may load but are
/// never privileged: they fetch nothing and take their creator's origin. Every
/// other `about:` address is refused. Refusing these two broke the sign-in
/// security check (`docs/analysis/webview-surface.md` section 12).
pub fn evaluate(uri: &str) -> UriPolicy {
    let inert_about = ["about:blank", "about:srcdoc"]
        .iter()
        .any(|base| uri.strip_prefix(base).is_some_and(|rest| rest.is_empty() || rest.starts_with(['#', '?'])));
    if inert_about {
        return UriPolicy {
            allowed: true,
            privileged_bridge_allowed: false,
            scheme: "about".into(),
            host: "none".into(),
        };
    }

    let Ok(parsed) = gtk4::glib::Uri::parse(uri, gtk4::glib::UriFlags::NONE) else {
        return UriPolicy::refused();
    };

    let scheme = parsed.scheme().to_string();
    let host = parsed.host().map(|h| h.to_string()).unwrap_or_default();
    let port = parsed.port();

    // Separate dangers: not HTTPS, no host to judge, userinfo that makes the
    // address misread, or a non-default port.
    let allowed = scheme.eq_ignore_ascii_case("https")
        && !host.is_empty()
        && parsed.userinfo().is_none()
        && (port == -1 || port == 443);

    UriPolicy {
        privileged_bridge_allowed: allowed && is_roblox_host(&host),
        allowed,
        scheme: if scheme.is_empty() { "invalid".into() } else { scheme },
        host: if host.is_empty() { "none".into() } else { host },
    }
}

/// Whether `uri`, refused by [`evaluate`], may still load in a frame inside a page.
///
/// A page builds these two itself, out of bytes it already has, and any browser
/// shows them in a frame. As the page itself they stay refused: the window would
/// show content with no host to name. A frame is given no bridge either way.
pub fn allowed_in_a_frame(uri: &str) -> bool {
    gtk4::glib::Uri::peek_scheme(uri).is_some_and(|scheme| ["blob", "data"].contains(&scheme.as_str()))
}

/// The largest bridge message accepted, in bytes (mocktail's figure). The page
/// chooses the length, so without a cap it could make the client allocate until
/// it dies.
pub const MAX_BRIDGE_COMMAND_BYTES: usize = 64 * 1024;

/// Whether a bridge message from a page is acceptable in principle.
///
/// Separate from [`evaluate`] because origin and size are independent failures
/// and the log should be able to say which happened.
pub fn bridge_message_acceptable(policy: &UriPolicy, len: usize) -> Result<(), &'static str> {
    if !policy.privileged_bridge_allowed {
        return Err("the page's origin may not use the bridge");
    }
    if len > MAX_BRIDGE_COMMAND_BYTES {
        return Err("the command is larger than the bridge accepts");
    }
    Ok(())
}

/// The path of `uri` for a log line: no query or fragment, and any segment that
/// is not a short plain word or an API version replaced by `<id>`, since either
/// can carry a ticket or an identifier (`docs/analysis/webview-surface.md`
/// section 4). What is left says which page was asked for.
pub fn loggable_path(uri: &str) -> String {
    let Ok(parsed) = gtk4::glib::Uri::parse(uri, gtk4::glib::UriFlags::NONE) else {
        return "(unparseable)".into();
    };
    let path = parsed.path().to_string();
    if path.is_empty() {
        return "/".into();
    }
    let word = |segment: &str| {
        segment.len() <= 32 && segment.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-' || b == b'_')
    };
    // Hidden, the version made `/v2/captcha` read as a captcha with somebody's
    // identifier in its address (#293).
    let version = |segment: &str| {
        segment.strip_prefix('v').is_some_and(|n| matches!(n.len(), 1 | 2) && n.bytes().all(|b| b.is_ascii_digit()))
    };
    let mut shown: Vec<&str> = Vec::new();
    for (index, segment) in path.split('/').enumerate() {
        if index >= 9 {
            shown.push("...");
            break;
        }
        shown.push(if segment.is_empty() || word(segment) || version(segment) { segment } else { "<id>" });
    }
    shown.join("/")
}

/// Name a hybrid-bridge command for a log line: `Module.function`, with the
/// feature for `Navigation.navigateToFeature`. Names only, never `params`.
/// `None` when it is not a hybrid command.
pub fn describe_command(command: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(command).ok()?;
    let object = value.as_object()?;
    let name = |v: Option<&serde_json::Value>| {
        v?.as_str()
            .filter(|s| !s.is_empty() && s.len() <= 64)
            .filter(|s| s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')))
            .map(str::to_string)
    };
    let module = name(object.get("moduleID"))?;
    let function = name(object.get("functionName"))?;
    let feature = object.get("params").and_then(|p| p.get("params")).and_then(|p| name(p.get("feature")));
    Some(match feature {
        Some(feature) => format!("{module}.{function}({feature})"),
        None => format!("{module}.{function}"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_logged_path_keeps_words_and_drops_query_and_identifiers() {
        assert_eq!(
            loggable_path("https://www.roblox.com/captcha/app/login?credentialsValue=somebody&x=1#frag"),
            "/captcha/app/login"
        );
        assert_eq!(loggable_path("https://www.roblox.com/users/123456/profile"), "/users/<id>/profile");
        assert_eq!(
            loggable_path("https://www.roblox.com/challenge/0f8fad5b-d9cb-469f-a165-70867728950e"),
            "/challenge/<id>"
        );
        assert_eq!(loggable_path("https://apis.roblox.com/v2/captcha"), "/v2/captcha");
        for hidden in ["v123", "v1a", "2"] {
            assert_eq!(loggable_path(&format!("https://apis.roblox.com/{hidden}/captcha")), "/<id>/captcha");
        }
        assert_eq!(loggable_path("https://www.roblox.com"), "/");
        assert_eq!(loggable_path("not a uri"), "(unparseable)");
    }

    #[test]
    fn a_command_is_named_without_its_parameters() {
        let navigate = r#"{"moduleID":"Navigation","functionName":"navigateToFeature","params":{"params":{"feature":"CaptchaSuccess","secret":"x"}},"callbackID":"c1"}"#;
        assert_eq!(describe_command(navigate).as_deref(), Some("Navigation.navigateToFeature(CaptchaSuccess)"));
        let plain = r#"{"moduleID":"Game","functionName":"launchGame","params":{"placeId":1}}"#;
        assert_eq!(describe_command(plain).as_deref(), Some("Game.launchGame"));
        for not_a_command in [
            "not json",
            r#"{"placeId":1}"#,
            r#"{"moduleID":"a b","functionName":"f"}"#,
            r#"{"moduleID":"M","functionName":"f/g"}"#,
        ] {
            assert_eq!(describe_command(not_a_command), None, "{not_a_command}");
        }
        // A feature that is not a plain identifier is left out rather than printed.
        let odd =
            r#"{"moduleID":"Navigation","functionName":"navigateToFeature","params":{"params":{"feature":"a b"}}}"#;
        assert_eq!(describe_command(odd).as_deref(), Some("Navigation.navigateToFeature"));
    }

    #[test]
    fn a_roblox_page_may_load_and_may_use_the_bridge() {
        let p = evaluate("https://www.roblox.com/my/account");
        assert!(p.allowed);
        assert!(p.privileged_bridge_allowed);
        assert_eq!(p.host, "www.roblox.com");
    }

    #[test]
    fn the_bare_root_counts_as_roblox() {
        assert!(evaluate("https://roblox.com/").privileged_bridge_allowed);
    }

    /// The reason `is_roblox_host` checks a boundary rather than a suffix.
    /// Both of these are registrable by anybody.
    #[test]
    fn a_lookalike_domain_may_load_but_never_gets_the_bridge() {
        for host in ["https://notroblox.com/", "https://myroblox.com/"] {
            let p = evaluate(host);
            assert!(p.allowed, "{host} should still render");
            assert!(!p.privileged_bridge_allowed, "{host} must not get the bridge");
        }
    }

    /// The phishing shape. Host is `evil.example`; a user skimming the address
    /// bar sees Roblox. Refused outright rather than merely unprivileged,
    /// because there is no legitimate reason for userinfo here at all.
    #[test]
    fn a_userinfo_component_is_refused_outright() {
        let p = evaluate("https://www.roblox.com@evil.example/pay");
        assert!(!p.allowed);
        assert!(!p.privileged_bridge_allowed);
    }

    #[test]
    fn plaintext_http_is_refused_even_for_roblox() {
        let p = evaluate("http://www.roblox.com/");
        assert!(!p.allowed);
        assert!(!p.privileged_bridge_allowed);
    }

    #[test]
    fn a_non_default_port_is_refused() {
        assert!(!evaluate("https://www.roblox.com:8443/").allowed);
        // ...and the default, written out, is still the default.
        assert!(evaluate("https://www.roblox.com:443/").allowed);
    }

    #[test]
    fn the_scheme_and_host_comparisons_ignore_case() {
        let p = evaluate("HTTPS://WWW.ROBLOX.COM/");
        assert!(p.allowed);
        assert!(p.privileged_bridge_allowed);
    }

    #[test]
    fn about_blank_loads_but_is_not_privileged() {
        let p = evaluate("about:blank");
        assert!(p.allowed);
        assert!(!p.privileged_bridge_allowed);
    }

    #[test]
    fn an_iframe_srcdoc_document_loads_but_is_not_privileged() {
        // The sign-in security check's own frames; refusing this made the
        // check fail every attempt with "please try again".
        let p = evaluate("about:srcdoc");
        assert!(p.allowed);
        assert!(!p.privileged_bridge_allowed);
    }

    #[test]
    fn the_inert_about_documents_may_carry_a_query_or_fragment() {
        for uri in ["about:blank#x", "about:blank?x", "about:srcdoc#frame-1", "about:srcdoc?"] {
            let p = evaluate(uri);
            assert!(p.allowed, "{uri}");
            assert!(!p.privileged_bridge_allowed, "{uri}");
        }
    }

    #[test]
    fn every_other_about_address_is_still_refused() {
        for uri in [
            "about:",
            "about:config",
            "about:blankx",
            "about:srcdocx",
            "about:srcdoc/../config",
            "about:blank/x",
            "about://blank",
            " about:blank",
        ] {
            assert!(!evaluate(uri).allowed, "{uri:?} was allowed");
        }
    }

    #[test]
    fn nonsense_is_refused_and_says_so_in_the_log_fields() {
        let p = evaluate("not a uri at all");
        assert!(!p.allowed);
        assert_eq!(p.scheme, "invalid");
        assert_eq!(p.host, "none");
    }

    #[test]
    fn other_schemes_do_not_sneak_through() {
        for uri in ["file:///etc/passwd", "javascript:alert(1)", "data:text/html,<b>x"] {
            assert!(!evaluate(uri).allowed, "{uri}");
        }
    }

    #[test]
    fn only_what_a_page_builds_itself_is_let_into_a_frame() {
        for uri in ["blob:https://www.roblox.com/0f8f", "data:text/html,<b>x", "DATA:text/html,x"] {
            assert!(allowed_in_a_frame(uri), "{uri}");
            let page = evaluate(uri);
            assert!(!page.allowed && !page.privileged_bridge_allowed, "{uri}");
        }
        for uri in [
            "http://www.roblox.com/",
            "https://www.roblox.com:8443/",
            "https://www.roblox.com@evil.example/",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "about:config",
            "roblox://placeId=1",
            "",
            "blob",
        ] {
            assert!(!allowed_in_a_frame(uri), "{uri}");
        }
    }

    #[test]
    fn an_oversized_command_is_refused_separately_from_a_bad_origin() {
        let good = evaluate("https://www.roblox.com/");
        assert!(bridge_message_acceptable(&good, 32).is_ok());
        assert_eq!(
            bridge_message_acceptable(&good, MAX_BRIDGE_COMMAND_BYTES + 1),
            Err("the command is larger than the bridge accepts")
        );
        let bad = evaluate("https://notroblox.com/");
        assert_eq!(bridge_message_acceptable(&bad, 32), Err("the page's origin may not use the bridge"));
    }
}
