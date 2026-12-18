//! Roblox's macOS client, for the Rosemary runtime (ADR-066): which build is
//! current, where it comes from, how it is unpacked, and what can be said about
//! its code signature.
//!
//! Nothing here runs anything, and none of it is shared with the Android
//! download in [`crate::download`], which has a published hash to check against.
//! The macOS archive publishes none (measured in
//! `docs/analysis/macos-runtime.md`), so the only integrity check there can be
//! is the code signature, and [`codesign`] does not yet complete it.

pub mod codesign;
mod extract;

pub use extract::{extract_app, ExtractError};

use crate::Unreachable;

/// The settings CDN's client-version endpoint, exact host (the metadata rule in
/// [`crate::url_policy`]).
pub const VERSION_HOST: &str = "clientsettingscdn.roblox.com";
/// Where the archives are served from.
pub const ARCHIVE_HOST: &str = "setup.rbxcdn.com";

/// What `v2/client-version/MacPlayer` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientVersion {
    /// The human version, `0.741.0.7411056`.
    pub version: String,
    /// The build's key on the CDN, `version-3bc33ee7ffad426f`.
    pub upload: String,
}

/// `version-` and 16 hex digits is what the CDN has served; anything else is
/// not put into a URL, because the value arrives from a network answer.
fn valid_upload(s: &str) -> bool {
    s.strip_prefix("version-").is_some_and(|h| !h.is_empty() && h.len() <= 32 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn valid_version(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

pub fn parse_client_version(json: &serde_json::Value, url: &str) -> Result<ClientVersion, Unreachable> {
    let field = |k: &str| json.get(k).and_then(|v| v.as_str());
    let (Some(version), Some(upload)) = (field("version"), field("clientVersionUpload")) else {
        return Err(Unreachable::Malformed { url: url.into(), why: "no version or clientVersionUpload in the answer".into() });
    };
    if !valid_version(version) || !valid_upload(upload) {
        return Err(Unreachable::Malformed { url: url.into(), why: "the version or upload key has an unexpected shape".into() });
    }
    Ok(ClientVersion { version: version.into(), upload: upload.into() })
}

/// The current macOS Player build, as Roblox's own endpoint serves it.
pub fn latest_player() -> Result<ClientVersion, Unreachable> {
    let url = format!("https://{VERSION_HOST}/v2/client-version/MacPlayer");
    parse_client_version(&crate::http::get_json(&url)?, &url)
}

/// The archive's URL for `upload`, or `None` if the key is not one the CDN
/// serves.
pub fn archive_url(upload: &str) -> Option<String> {
    valid_upload(upload).then(|| format!("https://{ARCHIVE_HOST}/mac/{upload}-RobloxPlayer.zip"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_answer_shape_seen_from_the_endpoint_parses() {
        let v = parse_client_version(&json!({"version":"0.741.0.7411056","clientVersionUpload":"version-3bc33ee7ffad426f"}), "u").unwrap();
        assert_eq!(v.upload, "version-3bc33ee7ffad426f");
        assert_eq!(archive_url(&v.upload).unwrap(), "https://setup.rbxcdn.com/mac/version-3bc33ee7ffad426f-RobloxPlayer.zip");
    }

    #[test]
    fn a_missing_or_hostile_field_is_malformed_and_never_reaches_a_url() {
        assert!(parse_client_version(&json!({}), "u").is_err());
        assert!(parse_client_version(&json!({"version":"1.2","clientVersionUpload":"version-../../x"}), "u").is_err());
        assert!(parse_client_version(&json!({"version":"1.2 ","clientVersionUpload":"version-ab"}), "u").is_err());
        assert_eq!(archive_url("version-a/../b"), None);
        assert_eq!(archive_url("evil"), None);
    }
}
