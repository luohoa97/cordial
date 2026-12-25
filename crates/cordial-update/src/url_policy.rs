//! Which URLs Cordial will connect to, and how a redirect is followed.
//!
//! [`crate::apk_signature`] checks the bytes and says nothing about where Cordial connected or
//! what it sent, so a URL a provider hands back is a string chosen by somebody else
//! ([ADR-025](../../../docs/adr/ADR-025-fetching-from-a-third-party-mirror.md)). A client that
//! follows redirects validates the first URL and then goes anywhere, so [`walk`] turns that off
//! and re-checks every target in full.

use crate::Unreachable;
use http::Uri;
use std::time::Duration;

/// Which hosts a URL may name, and whether subdomains of them count.
///
/// Built by whoever makes the request (see [`crate::provider::mirror::Mirror`]), so a user who
/// configures another endpoint can list its hosts. The user writes the list and never the mirror:
/// a `302` to an unlisted host is refused.
#[derive(Debug, Clone)]
pub struct Allowed {
    pub hosts: Vec<String>,
    /// Whether a subdomain of an allowed name is also allowed.
    ///
    /// True for downloads, whose CDN hostnames cannot be listed in advance. False for metadata:
    /// nothing signs the version list, so the host that gives it is kept exact.
    pub subdomains: bool,
}

impl Allowed {
    pub fn exactly(host: impl Into<String>) -> Self {
        Allowed { hosts: vec![host.into()], subdomains: false }
    }

    pub fn any_of(hosts: impl IntoIterator<Item = String>) -> Self {
        Allowed { hosts: hosts.into_iter().collect(), subdomains: true }
    }
}

/// At most five hops, so at most six requests. A chain longer than this is
/// either a loop or a provider doing something Cordial should not be following
/// blind, and both want the same answer.
const MAX_REDIRECTS: usize = 5;

/// Why a URL was not connected to. Each variant is its own sentence, because plain HTTP, an
/// unknown host and a redirect loop mean different things to a user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rejected {
    Unparseable { url: String },
    NotHttps { url: String, scheme: String },
    HostNotAllowed { url: String, host: String },
    UnexpectedPort { url: String, port: u16 },
    CarriesCredentials { url: String },
    TooManyRedirects { url: String },
    RelativeRedirect { url: String, target: String },
}

impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Rejected::Unparseable { url } => {
                write!(f, "the provider offered something that is not a URL: {url}")
            }
            Rejected::NotHttps { url, scheme } => {
                write!(f, "the provider offered a {scheme} URL and Cordial only fetches over https: {url}")
            }
            Rejected::HostNotAllowed { url, host } => write!(
                f,
                "the provider tried to send Cordial to {host}, which is not a host it downloads \
                 from: {url}"
            ),
            Rejected::UnexpectedPort { url, port } => {
                write!(f, "the provider named port {port} rather than 443, so Cordial did not connect: {url}")
            }
            Rejected::CarriesCredentials { url } => write!(
                f,
                "the provider offered a URL carrying credentials in it, which Cordial refuses \
                 rather than sends: {url}"
            ),
            Rejected::TooManyRedirects { url } => write!(
                f,
                "fetching {url} redirected more than {MAX_REDIRECTS} times without arriving \
                 anywhere"
            ),
            Rejected::RelativeRedirect { url, target } => write!(
                f,
                "fetching {url} was redirected to {target}, which Cordial cannot resolve safely \
                 and will not guess at"
            ),
        }
    }
}

impl From<Rejected> for Unreachable {
    fn from(r: Rejected) -> Self {
        Unreachable::Malformed { url: r.url().to_string(), why: r.to_string() }
    }
}

impl Rejected {
    fn url(&self) -> &str {
        match self {
            Rejected::Unparseable { url }
            | Rejected::NotHttps { url, .. }
            | Rejected::HostNotAllowed { url, .. }
            | Rejected::UnexpectedPort { url, .. }
            | Rejected::CarriesCredentials { url }
            | Rejected::TooManyRedirects { url }
            | Rejected::RelativeRedirect { url, .. } => url,
        }
    }
}

/// Does `candidate` name the same host as `allowed`, or one under it?
///
/// A label boundary is required: a substring match would accept `evilapkpure.com` for
/// `apkpure.com`.
fn host_matches(candidate: &str, allowed: &str, subdomains: bool) -> bool {
    let c = candidate.trim_end_matches('.').to_ascii_lowercase();
    let a = allowed.to_ascii_lowercase();
    c == a || (subdomains && c.ends_with(&format!(".{a}")))
}

/// Check one URL against `allowed`, and return its host.
///
/// Parsed with [`http::Uri`], not searched as a string: `https://api.pureapk.com@evil.example/`
/// reads as the allowed host and its host is `evil.example`. Userinfo is refused outright, since
/// no URL fetched here has business carrying it.
pub fn check(url: &str, allowed: &Allowed) -> Result<String, Rejected> {
    let uri: Uri = url.parse().map_err(|_| Rejected::Unparseable { url: url.to_string() })?;

    let scheme = uri.scheme_str().unwrap_or("").to_ascii_lowercase();
    if scheme != "https" {
        return Err(Rejected::NotHttps {
            url: url.to_string(),
            scheme: if scheme.is_empty() { "relative".into() } else { scheme },
        });
    }

    let authority = uri.authority().ok_or_else(|| Rejected::Unparseable { url: url.to_string() })?;
    if authority.as_str().contains('@') {
        return Err(Rejected::CarriesCredentials { url: url.to_string() });
    }

    if let Some(port) = uri.port_u16() {
        if port != 443 {
            return Err(Rejected::UnexpectedPort { url: url.to_string(), port });
        }
    }

    let host = uri.host().ok_or_else(|| Rejected::Unparseable { url: url.to_string() })?;
    if !allowed.hosts.iter().any(|a| host_matches(host, a, allowed.subdomains)) {
        return Err(Rejected::HostNotAllowed { url: url.to_string(), host: host.to_string() });
    }

    Ok(host.to_ascii_lowercase())
}

/// The host of a URL, or a refusal naming the URL. Shared so there is one copy of the rule.
pub fn host_of(url: &str) -> Result<String, Unreachable> {
    url.parse::<Uri>().ok().and_then(|u| u.host().map(|h| h.to_ascii_lowercase())).ok_or_else(|| {
        Unreachable::Malformed { url: url.to_string(), why: "this is not a URL with a host in it".into() }
    })
}

/// The client used for everything in this module.
///
/// Redirects are off, because [`walk`] follows them itself and a client that did too would defeat
/// the checks. https is required at the transport as well as in [`check`]. Status codes are not
/// errors: a `302` is not a failure here, and a `503`'s body is read.
pub fn agent(connect: Duration, transfer: Duration) -> ureq::Agent {
    let config = ureq::config::Config::builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .https_only(true)
        .user_agent(crate::http::USER_AGENT)
        .timeout_connect(Some(connect))
        .timeout_global(Some(transfer))
        .build();
    ureq::Agent::new_with_config(config)
}

/// GET `url`, following redirects by hand and re-checking every one.
///
/// A final 4xx or 5xx comes back as a response, not an error, so the caller can name the host
/// that refused: "mirror down" and "your network is broken" look the same from inside.
pub fn walk(
    agent: &ureq::Agent,
    url: &str,
    allowed: &Allowed,
    headers: &[(&str, &str)],
) -> Result<(String, ureq::http::Response<ureq::Body>), Unreachable> {
    walk_within(agent, url, allowed, headers, None)
}

/// [`walk`], with `limit` in place of the agent's own for each request.
pub(crate) fn walk_within(
    agent: &ureq::Agent,
    url: &str,
    allowed: &Allowed,
    headers: &[(&str, &str)],
    limit: Option<Duration>,
) -> Result<(String, ureq::http::Response<ureq::Body>), Unreachable> {
    let mut current = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        check(&current, allowed)?;

        let mut request = agent.get(&current);
        if limit.is_some() {
            request = request.config().timeout_global(limit).build();
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let response =
            request.call().map_err(|e| Unreachable::Transport { url: current.clone(), why: e.to_string() })?;

        let status = response.status().as_u16();
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Ok((current, response));
        }

        let target = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| Unreachable::Malformed {
                url: current.clone(),
                why: format!("the host answered {status} with no location to redirect to"),
            })?
            .to_string();

        current = resolve_redirect(&current, target)?;
    }
    Err(Rejected::TooManyRedirects { url: url.to_string() }.into())
}

/// Resolve one redirect's `Location` against the hop it came from.
///
/// An `https://` target is taken as it is (and checked by [`walk`]), and an origin-relative one,
/// which CDNs use and which cannot change host, is joined to the hop. Anything else is refused.
/// Split out so tests can match the [`Rejected`] variant without a server.
fn resolve_redirect(current: &str, target: String) -> Result<String, Rejected> {
    if target.starts_with("https://") {
        Ok(target)
    } else if let Some(rest) = target.strip_prefix('/') {
        // `check` already parsed `current`, so this failure is not reachable in practice.
        let base: Uri = current.parse().map_err(|_| Rejected::Unparseable { url: current.to_string() })?;
        Ok(format!("https://{}/{rest}", base.authority().map(|a| a.as_str()).unwrap_or_default()))
    } else if let Some((scheme, _)) = target.split_once("://") {
        // Another scheme, usually an `http://` downgrade: refused for the scheme, not for being
        // relative.
        Err(Rejected::NotHttps { url: current.to_string(), scheme: scheme.to_ascii_lowercase() })
    } else {
        Err(Rejected::RelativeRedirect { url: current.to_string(), target })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metadata() -> Allowed {
        Allowed::exactly("api.pureapk.com")
    }

    fn downloads() -> Allowed {
        Allowed::any_of(["pureapk.com", "apkpure.com", "winudf.com"].map(String::from))
    }

    /// The metadata list is narrower, one host and no subdomains: a CDN may serve a
    /// signature-checked archive, not say which versions exist.
    #[test]
    fn the_download_cdn_is_not_trusted_to_answer_the_metadata_question() {
        assert!(check("https://api.pureapk.com/m/v3/cms/app_version", &metadata()).is_ok());
        assert!(matches!(
            check("https://download.winudf.com/m/v3/cms/app_version", &metadata()),
            Err(Rejected::HostNotAllowed { host, .. }) if host == "download.winudf.com"
        ));
        // The list is exact, so even a subdomain of the metadata host is not a
        // second metadata host.
        assert!(matches!(check("https://cdn.api.pureapk.com/x", &metadata()), Err(Rejected::HostNotAllowed { .. })));
    }

    #[test]
    fn the_cdn_is_allowed_for_downloads() {
        assert!(check("https://d.cdnpure.com/b/APK/x", &downloads()).is_err());
        assert!(check("https://download.winudf.com/x.apk", &downloads()).is_ok());
        assert!(check("https://apkpure.com/x.apk", &downloads()).is_ok());
    }

    /// **The one a substring match gets wrong.** Registering `evilapkpure.com`
    /// costs about ten pounds, and against a `contains` check it buys the
    /// entire download allow-list.
    #[test]
    fn a_host_that_merely_ends_with_an_allowed_name_is_not_a_subdomain_of_it() {
        assert!(matches!(
            check("https://evilapkpure.com/x.apk", &downloads()),
            Err(Rejected::HostNotAllowed { host, .. }) if host == "evilapkpure.com"
        ));
        assert!(matches!(
            check("https://apkpure.com.evil.example/x.apk", &downloads()),
            Err(Rejected::HostNotAllowed { .. })
        ));
    }

    /// **The one a human reading the string gets wrong.** The host here is
    /// `evil.example`; everything before the `@` is a username.
    #[test]
    fn userinfo_that_looks_like_an_allowed_host_is_refused() {
        let u = "https://api.pureapk.com@evil.example/m/v3/cms/app_version";
        assert!(matches!(check(u, &metadata()), Err(Rejected::CarriesCredentials { .. })));
    }

    #[test]
    fn a_trailing_root_dot_does_not_smuggle_a_host_past_the_list() {
        assert!(check("https://api.pureapk.com./x", &metadata()).is_ok());
        assert!(check("https://API.PUREAPK.COM/x", &metadata()).is_ok());
    }

    #[test]
    fn plain_http_and_odd_ports_are_refused_separately() {
        assert!(matches!(check("http://api.pureapk.com/x", &metadata()), Err(Rejected::NotHttps { .. })));
        assert!(matches!(
            check("https://api.pureapk.com:8443/x", &metadata()),
            Err(Rejected::UnexpectedPort { port: 8443, .. })
        ));
        // 443 stated explicitly is the same as not stating it.
        assert!(check("https://api.pureapk.com:443/x", &metadata()).is_ok());
    }

    #[test]
    fn a_refusal_says_which_host_it_refused() {
        let e = check("https://evil.example/x.apk", &downloads()).unwrap_err();
        assert!(e.to_string().contains("evil.example"), "{e}");
    }

    /// **A user-configured list is still a list.** The point of making the
    /// hosts a value rather than a constant was to let somebody name their own
    /// endpoint -- not to let whatever they named send Cordial anywhere else.
    #[test]
    fn a_custom_list_still_refuses_everything_not_on_it() {
        let mine = Allowed::any_of(["mirror.example".to_string()]);
        assert!(check("https://mirror.example/x.apk", &mine).is_ok());
        assert!(check("https://cdn.mirror.example/x.apk", &mine).is_ok());
        assert!(matches!(check("https://apkpure.com/x.apk", &mine), Err(Rejected::HostNotAllowed { .. })));
    }

    #[test]
    fn host_of_reads_the_host_out_of_a_url() {
        assert_eq!(host_of("https://api.pureapk.com/x").unwrap(), "api.pureapk.com");
        assert_eq!(host_of("https://API.PUREAPK.COM/x").unwrap(), "api.pureapk.com");
        assert!(host_of("not a url").is_err());
    }

    /// An absolute `http://` target is refused for its scheme, not labelled `RelativeRedirect`.
    #[test]
    fn an_absolute_non_https_redirect_target_is_refused_for_its_scheme_not_as_relative() {
        let e = resolve_redirect("https://good.example/start", "http://evil.example/x.apk".into()).unwrap_err();
        assert!(
            matches!(e, Rejected::NotHttps { ref scheme, .. } if scheme == "http"),
            "an absolute http:// target must be refused for its scheme, not called relative: {e:?}"
        );
    }

    /// A same-origin absolute target is still followed and re-checked as
    /// `https`, unaffected by the branch above — the control that says the fix
    /// did not turn every redirect into a scheme refusal.
    #[test]
    fn an_absolute_https_target_is_followed_as_is() {
        assert_eq!(
            resolve_redirect("https://good.example/start", "https://good.example/next".into()).unwrap(),
            "https://good.example/next"
        );
    }

    /// An origin-relative target is resolved against the hop it came from —
    /// unaffected by the fix above, which only changes how a target *with* a
    /// scheme is classified.
    #[test]
    fn an_origin_relative_target_resolves_against_its_hop() {
        assert_eq!(resolve_redirect("https://good.example/a/b", "/c/d".into()).unwrap(), "https://good.example/c/d");
    }

    /// No scheme and no leading slash is what `RelativeRedirect` is left for.
    #[test]
    fn a_target_with_no_scheme_and_no_leading_slash_is_still_relative() {
        let e = resolve_redirect("https://good.example/start", "updates/latest.json".into()).unwrap_err();
        assert!(matches!(e, Rejected::RelativeRedirect { .. }), "{e:?}");
    }
}
