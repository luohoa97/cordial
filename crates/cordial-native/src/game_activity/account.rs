use super::*;

/// Hand the framework layer the signed-in identity that
/// `NativeUserJavaInterface` and `StartAppParams` answer from. Takes no engine
/// symbol, but must run before `nativeAppBridgeV2StartAppWithParams`, which
/// copies four of these fields once and never asks again.
///
/// A username identifies a person: it is never printed on either side. See
/// `identity` in `cordial-runtime`.
pub fn identity_publish(
    user_id: i64,
    username: &str,
    display_name: &str,
    membership_type: i64,
    is_under13: bool,
    has_subscription: bool,
) {
    // A name carrying an interior nul is not something the engine produces,
    // and truncating one would publish a different account than the one that
    // signed in. Refused whole instead.
    let (Ok(user), Ok(display)) = (CString::new(username), CString::new(display_name)) else {
        return;
    };
    // SAFETY: both pointers are valid for the duration of the call, and the
    // C side copies out of them before returning.
    unsafe {
        cordial_identity_publish(
            user_id,
            user.as_ptr(),
            display.as_ptr(),
            membership_type,
            is_under13 as c_int,
            has_subscription as c_int,
        )
    }
}

/// Put the mirrors back to reporting nobody, on a logout.
pub fn identity_clear() {
    // SAFETY: no arguments, and the C side takes its own lock.
    unsafe { cordial_identity_clear() }
}

/// Install the sinks the DataModel notification handler reports through.
///
/// `on_login` receives a `DID_LOG_IN` payload; `on_logout` is called with
/// nothing on a `DID_LOG_OUT`. Both are plain `extern "C"` functions with
/// static lifetime, which is why the C side can hold them for the life of
/// the process.
pub fn identity_set_sinks(on_login: unsafe extern "C" fn(*const c_char), on_logout: extern "C" fn()) {
    // SAFETY: both are static function pointers with C ABI.
    unsafe { cordial_identity_set_sinks(Some(on_login), Some(on_logout)) }
}

/// A cookie jar on its way between the engine and the profile directory.
///
/// The value is a live session, so anybody who reads it in a log owns the
/// account. `Debug` reports only the length, and reading the bytes takes a
/// deliberate [`Jar::expose`].
pub struct Jar(String);

impl Jar {
    /// The bytes, for handing back to the engine or writing to the profile.
    /// Every caller of this is a place to check for a leak.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn from_stored(value: String) -> Self {
        Jar(value)
    }
}

impl std::fmt::Debug for Jar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Jar({} bytes)", self.0.len())
    }
}

/// `JNICookieProtocol.updateOnSetCookieHandler`: hand the engine an object to
/// call when a response carries `Set-Cookie`.
///
/// `sink` receives the *host* the cookies came from, never the cookies. The host
/// is extracted before anything else reads the URL, because a Roblox query
/// string can carry a one-time authentication ticket (`native/cookies.cpp`).
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn cookies_register_handler(
    native: *mut c_void,
    sink: unsafe extern "C" fn(*const c_char),
) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `sink` is a plain
    // `extern "C"` fn with static lifetime, and `err` outlives the call.
    let rc = unsafe {
        cordial_cookies_set_host_sink(Some(sink));
        cordial_cookies_register_handler(native, err.as_mut_ptr() as *mut c_char, err.len())
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `NativeSettingsInterface.nativeGetCookiesForDomain(String) -> String`.
///
/// A jar that does not fit the buffer is an error, not truncated: half a cookie
/// still parses, and the next launch would fail authentication with no visible
/// cause.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn cookies_for_domain(native: *mut c_void, class_name: &str, domain: &str) -> Result<Jar, String> {
    let cls = CString::new(class_name).map_err(|e| e.to_string())?;
    let dom = CString::new(domain).map_err(|e| e.to_string())?;
    let mut out = vec![0u8; 256 * 1024];
    let mut needed: usize = 0;
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; every buffer outlives
    // the call, and the C side nul-terminates within `out_len`.
    let rc = unsafe {
        cordial_cookies_get_for_domain(
            native,
            cls.as_ptr(),
            dom.as_ptr(),
            out.as_mut_ptr() as *mut c_char,
            out.len(),
            &mut needed as *mut usize,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc != 0 {
        return Err(take_err(err));
    }
    out.truncate(needed);
    String::from_utf8(out).map(Jar).map_err(|_| "the engine's cookie jar was not UTF-8".to_string())
}
