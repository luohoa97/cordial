//! What a web window's log lines say about a security check, worked out from
//! what is visible outside the page. Free of GTK and WebKit so it is testable.

use std::time::{Duration, Instant};

/// Names and how often each was seen, in the order they first appeared.
pub type Counts = Vec<(String, u32)>;

pub fn bump(list: &mut Counts, key: String) {
    match list.iter_mut().find(|(k, _)| *k == key) {
        Some(entry) => entry.1 += 1,
        None => list.push((key, 1)),
    }
}

/// `list` for a log line, at most `cap` entries. The ones `keep` picks come
/// first and are never cut: a real report lost the check's own hosts in
/// "8 more".
pub fn counted(list: &[(String, u32)], cap: usize, keep: impl Fn(&str) -> bool) -> String {
    if list.is_empty() {
        return "none".into();
    }
    let (kept, rest): (Vec<_>, Vec<_>) = list.iter().partition(|(k, _)| keep(k));
    let cap = cap.max(kept.len());
    let mut shown: Vec<String> = kept
        .into_iter()
        .chain(rest)
        .take(cap)
        .map(|(k, n)| if *n > 1 { format!("{k} x{n}") } else { k.clone() })
        .collect();
    if list.len() > cap {
        shown.push(format!("{} more", list.len() - cap));
    }
    shown.join(", ")
}

/// Which security-check company a host belongs to. HUMAN's sensor is on ordinary
/// Roblox pages too, so only its `captcha.` hosts say that its check was loaded.
pub fn check_provider(host: &str) -> Option<&'static str> {
    let under = |domain: &str| host.strip_suffix(domain).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'));
    if ["px-cloud.net", "px-cdn.net", "perimeterx.net"].into_iter().any(under) {
        Some(if host.starts_with("captcha.") { "HUMAN check" } else { "HUMAN sensor" })
    } else if ["arkoselabs.com", "funcaptcha.com"].into_iter().any(under) {
        Some("Arkose")
    } else {
        None
    }
}

struct Refusal {
    /// Method and full address, to match a retry. Never printed: the path can
    /// hold an identifier.
    request: String,
    host: String,
    shown: String,
    count: u32,
    accepted: bool,
}

/// Requests a server turned down, and whether the same request got through
/// afterwards. A 403 that a retry clears is not what stopped the user.
#[derive(Default)]
pub struct Refusals(Vec<Refusal>);

impl Refusals {
    pub fn refused(&mut self, request: &str, host: &str, shown: String) {
        match self.0.iter_mut().find(|r| r.request == request && r.shown == shown) {
            Some(r) => {
                r.count += 1;
                r.accepted = false;
            }
            None => {
                self.0.push(Refusal { request: request.into(), host: host.into(), shown, count: 1, accepted: false })
            }
        }
    }

    pub fn accepted(&mut self, request: &str) {
        self.0.iter_mut().filter(|r| r.request == request).for_each(|r| r.accepted = true);
    }

    /// The refusals a retry got past, or the ones none did.
    pub fn list(&self, accepted: bool) -> Counts {
        let mut list = Counts::new();
        for r in self.0.iter().filter(|r| r.accepted == accepted) {
            match list.iter_mut().find(|(k, _)| *k == r.shown) {
                Some(entry) => entry.1 += r.count,
                None => list.push((r.shown.clone(), r.count)),
            }
        }
        list
    }

    pub fn host_failed(&self, host: &str) -> bool {
        self.0.iter().any(|r| r.host == host && !r.accepted)
    }
}

/// One press, from the moment it reached the view until the next one.
pub struct Hold {
    pub number: u32,
    /// How long the window had been open.
    pub at: Duration,
    pub since: Instant,
    pub length: Duration,
    /// How it ended, or `None` while it is down.
    pub ended: Option<&'static str>,
    pub lost_focus: bool,
    pub left_view: bool,
    /// `host status` of each request started since the press began. Not only since
    /// the release: a check may send its result while the button is still down.
    pub answers: Counts,
}

impl Hold {
    /// Clicks are only counted. A press that was cut short is told in full.
    pub fn worth_a_line(&self) -> bool {
        self.length >= Duration::from_secs(1)
            || self.lost_focus
            || self.left_view
            || self.ended.is_some_and(|how| how != "released")
    }

    pub fn describe(&self) -> String {
        let answers = counted(&self.answers, 6, |k| {
            let (host, status) = k.split_once(' ').unwrap_or((k, ""));
            check_provider(host).is_some() || !status.starts_with(['2', '3'])
        });
        format!(
            "press {}: held {:.1} s, {} s after opening, {}; window {}; pointer {}; answers to requests since: {answers}",
            self.number,
            self.length.as_secs_f32(),
            self.at.as_secs(),
            self.ended.unwrap_or("still down"),
            if self.lost_focus { "LOST FOCUS" } else { "kept focus" },
            if self.left_view { "LEFT THE PAGE" } else { "stayed on the page" },
        )
    }
}

/// How a security check ended, from the names of the bridge messages the page
/// sent. `None` when the page never mentioned one.
pub fn check_outcome(bridge: &[(String, u32)], presses: u32) -> Option<String> {
    let said = |name: &str| bridge.iter().any(|(k, _)| k.contains(name));
    if !said("(challenge") && !said("(Captcha") {
        return None;
    }
    Some(if said("(challengeCompleted)") || said("(CaptchaSuccess)") {
        format!("completed, presses {presses}")
    } else if said("(challengeInvalidated)") {
        format!("invalidated by the page, never completed, presses {presses}")
    } else if said("(challengeDisplayed)") || said("(CaptchaShown)") {
        format!("shown, never completed, presses {presses}")
    } else {
        "started, never shown".into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(names: &[&str]) -> Counts {
        names.iter().map(|n| (n.to_string(), 1)).collect()
    }

    #[test]
    fn a_refusal_counts_only_until_the_same_request_is_accepted() {
        let mut r = Refusals::default();
        r.refused("POST https://a/1", "a", "403 a/<id>".into());
        r.refused("POST https://a/2", "a", "403 a/<id>".into());
        // Another method, or another address behind the same masked path, says
        // nothing about this request.
        r.accepted("GET https://a/1");
        assert_eq!(r.list(false), [("403 a/<id>".to_string(), 2)]);
        assert!(r.list(true).is_empty());

        r.accepted("POST https://a/1");
        assert_eq!(r.list(false), [("403 a/<id>".to_string(), 1)]);
        assert_eq!(r.list(true), [("403 a/<id>".to_string(), 1)]);
        assert!(r.host_failed("a"));

        r.accepted("POST https://a/2");
        assert!(r.list(false).is_empty() && !r.host_failed("a"));
        // Refused again, and this time for good.
        r.refused("POST https://a/2", "a", "403 a/<id>".into());
        assert_eq!(r.list(false), [("403 a/<id>".to_string(), 2)]);
    }

    #[test]
    fn the_cap_never_cuts_what_must_be_kept() {
        let hosts = counts(&["one", "two", "three", "captcha.px-cdn.net", "bad"]);
        let keep = |h: &str| check_provider(h).is_some() || h == "bad";
        assert_eq!(counted(&hosts, 3, keep), "captcha.px-cdn.net, bad, one, 2 more");
        assert_eq!(counted(&hosts, 1, keep), "captcha.px-cdn.net, bad, 3 more");
        assert_eq!(counted(&hosts, 9, |_| false), "one, two, three, captcha.px-cdn.net, bad");
        assert_eq!(counted(&[], 3, keep), "none");
    }

    #[test]
    fn a_provider_is_matched_by_domain_and_the_sensor_is_not_the_check() {
        assert_eq!(check_provider("client.px-cloud.net"), Some("HUMAN sensor"));
        assert_eq!(check_provider("captcha.px-cdn.net"), Some("HUMAN check"));
        assert_eq!(check_provider("roblox-api.arkoselabs.com"), Some("Arkose"));
        assert_eq!(check_provider("funcaptcha.com"), Some("Arkose"));
        assert_eq!(check_provider("notpx-cloud.net"), None);
        assert_eq!(check_provider("px-cloud.net.example.com"), None);
        assert_eq!(check_provider("www.roblox.com"), None);
    }

    #[test]
    fn the_outcome_follows_the_last_step_the_page_reported() {
        let step = |names: &[&str]| {
            let bridge: Vec<String> = names.iter().map(|n| format!("Navigation.navigateToFeature({n})")).collect();
            check_outcome(&counts(&bridge.iter().map(String::as_str).collect::<Vec<_>>()), 2)
        };
        assert_eq!(step(&[]), None);
        assert_eq!(step(&["Home"]), None);
        assert_eq!(step(&["challengePageLoaded"]).as_deref(), Some("started, never shown"));
        let shown = ["challengeInitialized", "challengeDisplayed"];
        assert_eq!(step(&shown).as_deref(), Some("shown, never completed, presses 2"));
        assert_eq!(step(&["CaptchaShown"]), step(&shown));
        assert_eq!(
            step(&["challengeDisplayed", "challengeInvalidated"]).as_deref(),
            Some("invalidated by the page, never completed, presses 2")
        );
        assert_eq!(step(&["challengeDisplayed", "challengeCompleted"]).as_deref(), Some("completed, presses 2"));
        assert_eq!(step(&["CaptchaShown", "CaptchaSuccess"]).as_deref(), Some("completed, presses 2"));
    }

    #[test]
    fn a_click_is_only_counted_but_an_interrupted_one_is_told() {
        let mut hold = Hold {
            number: 3,
            at: Duration::from_secs(41),
            since: Instant::now(),
            length: Duration::from_millis(200),
            ended: Some("released"),
            lost_focus: false,
            left_view: false,
            answers: counts(&[
                "a 200",
                "b 200",
                "c 200",
                "d 200",
                "e 200",
                "f 200",
                "collector-x.px-cloud.net 200",
                "g 403",
            ]),
        };
        assert!(!hold.worth_a_line());
        hold.left_view = true;
        assert!(hold.worth_a_line());
        hold.left_view = false;
        hold.length = Duration::from_millis(16_800);
        assert!(hold.worth_a_line());
        assert_eq!(
            hold.describe(),
            "press 3: held 16.8 s, 41 s after opening, released; window kept focus; pointer stayed on the page; \
             answers to requests since: collector-x.px-cloud.net 200, g 403, a 200, b 200, c 200, d 200, 2 more"
        );
    }
}
