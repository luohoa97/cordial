//! What Roblox's web window decides, with no toolkit in it.
//!
//! Any runtime that shows one of these windows (Android's `cordial-shell`
//! dialog today, Rosemary's next) asks this crate rather than keeping its own
//! copy of a rule, so the two cannot drift.

pub mod captcha;

/// The title a web window shows.
///
/// `showDomainAsTitle` exists because a user in a payment flow needs to see who
/// they are actually talking to, so when the engine asks for it the host wins
/// over whatever title the page would like to call itself. Otherwise the title
/// the engine sent is used, and the host when it sent none.
pub fn dialog_title(show_domain_as_title: bool, requested: Option<&str>, host: &str) -> String {
    if show_domain_as_title {
        return host.to_string();
    }
    requested.unwrap_or(host).to_string()
}

#[cfg(test)]
mod tests {
    use super::dialog_title;

    #[test]
    fn domain_wins_when_asked() {
        assert_eq!(dialog_title(true, Some("Robux"), "www.roblox.com"), "www.roblox.com");
    }

    #[test]
    fn requested_title_is_used_otherwise() {
        assert_eq!(dialog_title(false, Some("Robux"), "www.roblox.com"), "Robux");
        assert_eq!(dialog_title(false, None, "www.roblox.com"), "www.roblox.com");
    }
}
