//! What Roblox's web window decides, with no toolkit, so that runtimes share the
//! rules.

pub mod captcha;
pub mod report;

/// The title a web window shows. With `showDomainAsTitle` the host wins over the
/// page's title, so a user in a payment flow sees who they are talking to.
/// Otherwise the engine's title, or the host when it sent none.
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
