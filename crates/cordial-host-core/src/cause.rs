//! What a log report may say of an error (ADR-101): one of these fixed phrases, and
//! never the error's own text, which can hold a path, an address or a name.

/// A `vpn-required` profile's check, which is no fault of Cordial's.
pub const VPN: &str = "VPN check";

/// What an error says, in lower case, and what it comes to. The first that fits is
/// used. The system's own errors are known by number, as their words are translated.
// ponytail: matched on wording, so an error reworded elsewhere becomes "another
// cause". Give the errors a type if that happens often.
const CAUSES: &[(&str, &str)] = &[
    ("os error 28)", "disk full"),
    ("os error 122)", "disk full"),
    ("os error 30)", "read-only disk"),
    ("os error 1)", "no permission"),
    ("os error 13)", "no permission"),
    ("os error 2)", "file missing"),
    ("os error 110)", "timeout"),
    ("os error 101)", "no connection"),
    ("os error 104)", "no connection"),
    ("os error 111)", "no connection"),
    ("os error 113)", "no connection"),
    ("timeout: ", "timeout"),
    ("timed out", "timeout"),
    ("did not answer within", "timeout"),
    ("has not answered an earlier request", "timeout"),
    ("host not found", "no connection"),
    ("lookup address", "no connection"),
    ("connection failed", "no connection"),
    ("peer certificate", "no secure connection"),
    ("rustls: ", "no secure connection"),
    ("answered http 403", "HTTP 403"),
    ("answered http 404", "HTTP 404"),
    ("answered http 429", "HTTP 429"),
    ("answered http 5", "server error"),
    ("answered http ", "refused by the server"),
    ("a reply cordial could not read", "unexpected answer"),
    ("network.json", VPN),
    ("should be installed beside the launcher", "Cordial is incomplete"),
    ("was not found next to the shell", "Cordial is incomplete"),
    ("the launch wrapper", "launch wrapper"),
    ("the environment variables in settings", "environment variables"),
    ("is not in cordial's store", "the chosen build is missing"),
    ("without the apk it came from", "the build is incomplete"),
    ("there is no file there", "file missing"),
    ("did not match its checksum", "wrong checksum"),
    ("signed by", "signature"),
    ("who signed", "signature"),
    ("signature", "signature"),
    ("signing block", "signature"),
    ("invalid zip archive", "damaged file"),
    ("encrypted file is damaged", "damaged file"),
    ("keyring is locked", "keyring locked"),
    ("needed a prompt", "keyring locked"),
    ("no default collection", "no keyring"),
    ("org.freedesktop.secrets", "no keyring"),
];

/// What `error` comes to.
pub fn of(error: &str) -> &'static str {
    let error = error.to_lowercase();
    CAUSES.iter().find(|(says, _)| error.contains(says)).map_or("another cause", |(_, cause)| *cause)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::Refusal;
    use std::io::Error;

    #[test]
    fn a_system_error_is_known_by_its_number() {
        for (number, cause) in [
            (libc::ENOSPC, "disk full"),
            (libc::EDQUOT, "disk full"),
            (libc::EACCES, "no permission"),
            (libc::EPERM, "no permission"),
            (libc::ENOENT, "file missing"),
            (libc::ETIMEDOUT, "timeout"),
            (libc::ECONNREFUSED, "no connection"),
            (libc::EIO, "another cause"),
        ] {
            let error = Error::from_raw_os_error(number);
            assert_eq!(of(&format!("/home/sam/x: {error}")), cause, "{error}");
        }
    }

    #[test]
    fn an_error_comes_to_a_fixed_phrase() {
        for (error, cause) in [
            ("could not reach https://example.org/sam: timeout: global", "timeout"),
            ("https://example.org/sam answered HTTP 403: hello sam", "HTTP 403"),
            ("https://example.org/sam answered HTTP 503", "server error"),
            ("https://example.org/sam answered HTTP 418", "refused by the server"),
            ("The launch wrapper \"sam\" was not found on PATH, so Cordial did not start.", "launch wrapper"),
            ("the desktop keyring is locked, and unlocking it is not something", "keyring locked"),
            ("the secret service has no default collection", "no keyring"),
            ("the secret service did not answer within 5 seconds", "timeout"),
            ("the encrypted file is damaged", "damaged file"),
            ("invalid Zip archive: /home/sam", "damaged file"),
            ("/home/sam/profile: sam's own words", "another cause"),
        ] {
            assert_eq!(of(error), cause);
        }
    }

    #[test]
    fn a_refusal_over_the_vpn_is_told_from_a_failure() {
        for refusal in [
            Refusal::NoCheck,
            Refusal::Unusable { path: "/home/sam/network.json".into(), why: "not JSON".into() },
            Refusal::CheckUnavailable { command: "sam".into(), why: "gone".into() },
            Refusal::CheckFailed { command: "sam".into(), code: "1".into(), detail: String::new() },
        ] {
            assert_eq!(of(&refusal.to_string()), VPN);
        }
    }
}
