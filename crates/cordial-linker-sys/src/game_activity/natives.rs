use super::*;

/// A static native on a named class taking up to three `String` arguments.
///
/// `NativeSettingsInterface.nativeSetFilesDirectory` and friends are how the
/// app tells the engine which directories it owns. Nothing here called them,
/// so the engine resolved `appData`, `cache`, `http` and `sounds` against the
/// working directory instead of absolute storage.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn call_static_strings(native: *mut c_void, class_name: &str, args: &[&str]) -> Result<(), String> {
    let cls = CString::new(class_name).map_err(|e| e.to_string())?;
    let owned: Vec<CString> =
        args.iter().map(|a| CString::new(*a).map_err(|e| e.to_string())).collect::<Result<_, _>>()?;
    let ptrs: Vec<*const c_char> = owned.iter().map(|c| c.as_ptr()).collect();
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; every buffer outlives the call.
    let rc = unsafe {
        cordial_call_static_strings(
            native,
            cls.as_ptr(),
            ptrs.as_ptr(),
            ptrs.len(),
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// A static, zero-argument native returning `boolean`. Added purely to
/// observe `NativeSettingsInterface.nativeIsLuaLoginEnabled()`'s own
/// verdict for `docs/design/sign-in.md` — diagnostic-only, does not drive
/// any UI or enter any credentials.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn call_static_bare_bool(native: *mut c_void, class_name: &str) -> Result<bool, String> {
    let cls = CString::new(class_name).map_err(|e| e.to_string())?;
    let mut out: c_int = -1;
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; every buffer outlives the call.
    let rc = unsafe {
        cordial_call_static_bare_bool(
            native,
            cls.as_ptr(),
            &mut out as *mut c_int,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(out != 0)
    } else {
        Err(take_err(err))
    }
}

/// A static, zero-argument native returning `String`.
///
/// `JNILinkingProtocol`'s message and field names are read this way — see
/// `native/deeplink.cpp`. Purely a read of a constant the engine already
/// holds; nothing is passed in.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn call_static_ret_string(native: *mut c_void, class_name: &str) -> Result<String, String> {
    let cls = CString::new(class_name).map_err(|e| e.to_string())?;
    let mut out = vec![0u8; 512];
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; every buffer outlives the call.
    let rc = unsafe {
        cordial_deeplink_protocol_string(
            native,
            cls.as_ptr(),
            out.as_mut_ptr() as *mut c_char,
            out.len(),
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(take_err(out))
    } else {
        Err(take_err(err))
    }
}

/// `maybeHandleColdStartProtocolLaunch(String) -> boolean`, on whichever of
/// `JNIBaseUrlProtocol` / `JNIWebLoginProtocol` is named.
///
/// The returned boolean is the engine's own answer to "did I take this
/// URL", and it is the only honest signal Cordial has about a deep link.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn cold_start_protocol_launch(native: *mut c_void, class_name: &str, url: &str) -> Result<bool, String> {
    let cls = CString::new(class_name).map_err(|e| e.to_string())?;
    let u = CString::new(url).map_err(|e| e.to_string())?;
    let mut out: c_int = -1;
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; every buffer outlives the call.
    let rc = unsafe {
        cordial_deeplink_cold_start(
            native,
            cls.as_ptr(),
            u.as_ptr(),
            &mut out as *mut c_int,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(out != 0)
    } else {
        Err(take_err(err))
    }
}

/// `init(Context)` on one of the linking protocol classes.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn protocol_init(native: *mut c_void, class_name: &str) -> Result<(), String> {
    let cls = CString::new(class_name).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `cls`/`err` outlive the call.
    let rc =
        unsafe { cordial_deeplink_protocol_init(native, cls.as_ptr(), err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// A static native taking one `String` and returning one —
/// `MessageBus.getLastRaw(String)`, which is how a publish is checked
/// rather than assumed.
/// A static native taking two `String`s and returning `String`.
///
/// `MessageBus.getMessageId(protocolName, methodId)` composes a bus id this
/// way. Asking the engine to compose it is the point: a subscriber that
/// spelled the id itself would be guessing at a constant the engine owns,
/// and would find out by never receiving anything.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn call_static_two_strings_ret_string(
    native: *mut c_void,
    class_name: &str,
    a: &str,
    b: &str,
) -> Result<String, String> {
    let cls = CString::new(class_name).map_err(|e| e.to_string())?;
    let ca = CString::new(a).map_err(|e| e.to_string())?;
    let cb = CString::new(b).map_err(|e| e.to_string())?;
    let mut out = vec![0u8; 512];
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; every buffer outlives the call.
    let rc = unsafe {
        cordial_deeplink_two_strings_ret_string(
            native,
            cls.as_ptr(),
            ca.as_ptr(),
            cb.as_ptr(),
            out.as_mut_ptr() as *mut c_char,
            out.len(),
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        let n = out.iter().position(|b| *b == 0).unwrap_or(out.len());
        Ok(String::from_utf8_lossy(&out[..n]).into_owned())
    } else {
        Err(take_err(err))
    }
}

/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn call_static_string_ret_string(
    native: *mut c_void,
    class_name: &str,
    arg: &str,
) -> Result<String, String> {
    let cls = CString::new(class_name).map_err(|e| e.to_string())?;
    let a = CString::new(arg).map_err(|e| e.to_string())?;
    // Generous, because a bus payload is JSON and truncation is reported as
    // an error rather than silently returning a prefix that still parses.
    let mut out = vec![0u8; 8192];
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; every buffer outlives the call.
    let rc = unsafe {
        cordial_deeplink_string_ret_string(
            native,
            cls.as_ptr(),
            a.as_ptr(),
            out.as_mut_ptr() as *mut c_char,
            out.len(),
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(take_err(out))
    } else {
        Err(take_err(err))
    }
}

/// A static native taking `(boolean, String)` — `setTaskSchedulerBackgroundMode`.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn call_static_bool_string(
    native: *mut c_void,
    class_name: &str,
    flag: bool,
    text: &str,
) -> Result<(), String> {
    let cls = CString::new(class_name).map_err(|e| e.to_string())?;
    let t = CString::new(text).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; every buffer outlives the call.
    let rc = unsafe {
        cordial_call_static_bool_string(
            native,
            cls.as_ptr(),
            if flag { 1 } else { 0 },
            t.as_ptr(),
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// A static native taking one `android.app.Activity` --
/// `NativeGLInterface.initMaquettesSDK(Activity)`. The Activity is a fresh
/// instance of Cordial's own class, the same kind the app-bridge
/// parameter objects carry as `vrContext`.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn call_static_activity(native: *mut c_void, class_name: &str) -> Result<(), String> {
    let cls = CString::new(class_name).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; buffers outlive the call.
    let rc =
        unsafe { cordial_call_static_activity(native, cls.as_ptr(), err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// A no-argument native on a named class. `nativeAppBridgeAppStart` is on
/// `NativeAppBridgeInterface`, not `NativeGLInterface`.
///
/// # Safety
///
/// As for [`call_static_activity`].
pub unsafe fn call_bare_on(native: *mut c_void, class_name: &str) -> Result<(), String> {
    let cls = CString::new(class_name).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; buffers outlive the call.
    let rc = unsafe {
        cordial_appbridge_call_bare_cls(native, cls.as_ptr(), err.as_mut_ptr() as *mut c_char, err.len())
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// A native taking nothing but the JNI pair — `nativeRetryInit`.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn call_bare(native: *mut c_void) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: as above.
    let rc = unsafe { cordial_call_bare(native, err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}
