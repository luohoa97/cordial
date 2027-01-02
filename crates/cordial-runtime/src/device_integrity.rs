//! `AccountProtocol` device integrity: the engine asking the host whether it can
//! attest the device, and for a token. Cordial cannot, and says so at once.
//!
//! No token is ever made up and support is never claimed. Protocol, method and
//! key names come from the engine's own `JNIAccountProtocol` getters. Answering
//! these two requests this way is Nightcap's idea (Apache-2.0, a Mocktail fork),
//! taken without its code (docs/design/sign-in.md).

use std::ffi::{c_char, c_int, c_void, CString};
use std::sync::OnceLock;

unsafe extern "C" {
    fn cordial_messagebus_set_request_handler(
        f: *mut c_void,
        protocol: *const c_char,
        method: *const c_char,
        sink: Sink,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
}

type Sink = extern "C" fn(*const c_char, *mut c_char, usize) -> c_int;

const CLASS: &str = "com/roblox/universalapp/account/JNIAccountProtocol";

/// The app's name for "no token provider". No getter answers it, unlike every
/// name in [`Names`]; it is read off the APK's string table.
const UNINITIALIZED: &str = "TOKEN_PROVIDER_UNINITIALIZED";

/// The getters needed, in the order of [`Names`]' fields.
const GETTERS: [&str; 6] = [
    "getProtocolName",
    "getDeviceIntegrityAvailableMethodName",
    "getGetIntegrityTokenMethodName",
    "getSupportKey",
    "getTokenKey",
    "getResultKey",
];

#[derive(Debug)]
struct Names {
    protocol: String,
    available: String,
    token: String,
    support_key: String,
    token_key: String,
    result_key: String,
}

static NAMES: OnceLock<Names> = OnceLock::new();

/// All six names, or the getters that gave none: a half-known vocabulary is not
/// one to answer in.
fn read_names(mut get: impl FnMut(&str) -> Option<String>) -> Result<Names, Vec<&'static str>> {
    match GETTERS.map(|getter| get(getter).filter(|value| !value.is_empty())) {
        [Some(protocol), Some(available), Some(token), Some(support_key), Some(token_key), Some(result_key)] => {
            Ok(Names { protocol, available, token, support_key, token_key, result_key })
        }
        answers => Err(GETTERS.into_iter().zip(answers).filter(|(_, a)| a.is_none()).map(|(g, _)| g).collect()),
    }
}

fn unsupported(names: &Names) -> String {
    serde_json::json!({ names.support_key.as_str(): false }).to_string()
}

fn no_token(names: &Names) -> String {
    serde_json::json!({ names.token_key.as_str(): "", names.result_key.as_str(): UNINITIALIZED }).to_string()
}

// The request itself is never read: both answers are fixed.
extern "C" fn on_available(_request: *const c_char, out: *mut c_char, out_len: usize) -> c_int {
    reply(unsupported, "availability asked, answered unsupported", out, out_len)
}

extern "C" fn on_token(_request: *const c_char, out: *mut c_char, out_len: usize) -> c_int {
    reply(no_token, "token asked for, answered with none", out, out_len)
}

fn reply(body: fn(&Names) -> String, said: &str, out: *mut c_char, out_len: usize) -> c_int {
    let Some(Ok(c)) = NAMES.get().map(|names| CString::new(body(names))) else { return 0 };
    tracing::info!(target: "integrity", "device integrity {said}");
    c_int::from(crate::ffi_util::write_response(c.as_bytes_with_nul(), out, out_len))
}

/// For log reports, which leave out `integrity` and Roblox's names in it (ADR-101).
fn unanswered() {
    tracing::warn!(target: "launch", "device-integrity requests go unanswered");
}

/// Bind the two handlers. Not fatal: with a name missing nothing is bound, and
/// the requests stay unanswered.
pub fn arm(symbol: impl Fn(&str) -> Option<*mut c_void>) {
    let names = read_names(|getter| {
        let f = symbol(&format!("Java_{}_{getter}", CLASS.replace('/', "_")))?;
        // SAFETY: `f` is the export named above, from a libroblox.so that is never unloaded.
        unsafe { cordial_native::game_activity::call_static_ret_string(f, CLASS) }.ok()
    });
    let names = match names {
        Ok(names) => NAMES.get_or_init(|| names),
        Err(missing) => {
            tracing::warn!(target: "integrity", "no name from {missing:?}; device-integrity requests go unanswered");
            unanswered();
            return;
        }
    };
    let Some(set) = symbol("Java_com_roblox_universalapp_messagebus_MessageBus_setRequestHandlerRaw") else {
        tracing::warn!(target: "integrity", "setRequestHandlerRaw is not exported; device-integrity requests go unanswered");
        unanswered();
        return;
    };
    tracing::debug!(target: "integrity", "engine's names: {names:?}");
    let Ok(protocol) = CString::new(names.protocol.as_str()) else { return };
    for (method, sink) in [(&names.available, on_available as Sink), (&names.token, on_token as Sink)] {
        let Ok(m) = CString::new(method.as_str()) else { continue };
        let mut err = vec![0u8; 512];
        // SAFETY: both strings outlive the call; `err` is only written into.
        let rc = unsafe {
            cordial_messagebus_set_request_handler(
                set,
                protocol.as_ptr(),
                m.as_ptr(),
                sink,
                err.as_mut_ptr() as *mut c_char,
                err.len(),
            )
        };
        if rc == 0 {
            tracing::debug!(target: "integrity", "{}.{method} handler bound", names.protocol);
        } else {
            let msg = String::from_utf8_lossy(&err);
            tracing::warn!(
                target: "integrity",
                "could not bind {}.{method}: {}",
                names.protocol,
                msg.trim_end_matches('\0')
            );
            unanswered();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stand-ins, not the engine's: each getter answers with its own name.
    fn names() -> Names {
        read_names(|getter| Some(format!("from-{getter}"))).unwrap()
    }

    #[test]
    fn support_is_never_claimed() {
        let answer: serde_json::Value = serde_json::from_str(&unsupported(&names())).unwrap();
        assert_eq!(answer, serde_json::json!({ "from-getSupportKey": false }));
    }

    #[test]
    fn the_token_is_empty_and_says_why() {
        let answer: serde_json::Value = serde_json::from_str(&no_token(&names())).unwrap();
        assert_eq!(
            answer,
            serde_json::json!({ "from-getTokenKey": "", "from-getResultKey": "TOKEN_PROVIDER_UNINITIALIZED" })
        );
    }

    #[test]
    fn a_getter_that_is_absent_or_empty_is_named_and_nothing_is_guessed() {
        let missing = read_names(|getter| match getter {
            "getSupportKey" => None,
            "getResultKey" => Some(String::new()),
            _ => Some("x".to_owned()),
        })
        .unwrap_err();
        assert_eq!(missing, ["getSupportKey", "getResultKey"]);
    }
}
