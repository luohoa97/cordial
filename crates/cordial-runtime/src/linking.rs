//! `Linking.openURL`: the engine asking the host to open a link.
//!
//! It is not an `Intent` but a message-bus *request* (protocol `Linking`, method
//! `openURL`, `{"url": ...}`, answered `{"success": <bool>}`), so it needs
//! `setRequestHandlerRaw`. The vocabulary comes from the engine's own getters
//! (`docs/analysis/deep-links.md`).

use std::ffi::{c_char, c_int, c_void, CString};

unsafe extern "C" {
    fn cordial_messagebus_set_request_handler(
        f: *mut c_void,
        protocol: *const c_char,
        method: *const c_char,
        sink: extern "C" fn(*const c_char, *mut c_char, usize) -> c_int,
        err: *mut c_char,
        err_len: usize,
    ) -> c_int;
}

/// Read out of a running engine, not inferred from the class names. See the
/// module doc.
const PROTOCOL: &str = "Linking";
const METHOD: &str = "openURL";

/// What the engine hands over, and the only field of it Cordial reads.
const URL_KEY: &str = "url";

/// Answer one `openURL` request, on the engine thread that issued it. It must not
/// wait on the GTK thread, which would stall the pump.
extern "C" fn on_open_url(request: *const c_char, out: *mut c_char, out_len: usize) -> c_int {
    // SAFETY: the bus hands over a NUL-terminated string it owns for the
    // duration of the call, which is exactly `borrow_request`'s contract.
    let Some(raw) = (unsafe { crate::ffi_util::borrow_request(request) }) else {
        return 0;
    };
    let opened = open_from_request(&raw.to_string_lossy());

    let body = if opened { "{\"success\":true}" } else { "{\"success\":false}" };
    let Ok(c) = CString::new(body) else { return 0 };
    if crate::ffi_util::write_response(c.as_bytes_with_nul(), out, out_len) {
        1
    } else {
        0
    }
}

/// Parse the request and open the URL, returning whether it actually opened.
///
/// **Never logs the URL**, which can carry credentials. **Never reports success
/// it did not achieve**, since Lua shows the user something based on it.
fn open_from_request(raw: &str) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(raw) else {
        tracing::warn!(target: "linking", "openURL request was not JSON");
        return false;
    };
    let Some(url) = value.get(URL_KEY).and_then(|u| u.as_str()) else {
        tracing::warn!(target: "linking", "openURL request carried no {URL_KEY:?}");
        return false;
    };
    // Attacker-controlled (an experience's script or a web page):
    // `urlopen::open` refuses anything but http and https. The engine's own
    // scheme check is not relied on.
    match cordial_plugins::urlopen::open(url) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!(target: "linking", "openURL refused: {e}");
            false
        }
    }
}

/// Bind the handler, once the message bus exists. Failure is reported, not fatal.
pub fn arm(symbol: impl Fn(&str) -> Option<*mut c_void>) {
    let Some(set) = symbol("Java_com_roblox_universalapp_messagebus_MessageBus_setRequestHandlerRaw") else {
        tracing::warn!(target: "linking", "setRequestHandlerRaw is not exported; external links will not open");
        return;
    };
    let protocol = CString::new(PROTOCOL).expect("literal");
    let method = CString::new(METHOD).expect("literal");
    let mut err = vec![0u8; 512];
    // SAFETY: both strings outlive the call; `err` is only written into.
    let rc = unsafe {
        cordial_messagebus_set_request_handler(
            set,
            protocol.as_ptr(),
            method.as_ptr(),
            on_open_url,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        tracing::debug!(target: "linking", "{PROTOCOL}.{METHOD} handler bound");
    } else {
        let msg = String::from_utf8_lossy(&err);
        tracing::warn!(target: "linking", "could not bind {PROTOCOL}.{METHOD}: {}", msg.trim_end_matches('\0'));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_with_no_url_is_refused_rather_than_guessed_at() {
        assert!(!open_from_request("{}"));
        assert!(!open_from_request(r#"{"notaurl":"https://example.com"}"#));
    }

    #[test]
    fn a_malformed_request_is_refused() {
        assert!(!open_from_request("not json at all"));
        assert!(!open_from_request(""));
    }

    #[test]
    fn a_refused_scheme_reports_failure_and_does_not_lie() {
        // The engine's Lua shows the user something based on this boolean, so
        // these must be false rather than optimistic. They also never reach
        // the bus: `urlopen` validates before connecting.
        for hostile in [
            r#"{"url":"file:///etc/passwd"}"#,
            r#"{"url":"javascript:alert(1)"}"#,
            r#"{"url":"mailto:someone@example.com"}"#,
            r#"{"url":"example.com"}"#,
        ] {
            assert!(!open_from_request(hostile), "{hostile} must be refused");
        }
    }
}
