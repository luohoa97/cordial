use super::*;

/// `FlagJniInterface.nativeInitializeNativeFlags` — what `bootstrapTheApp`
/// exists to reach. Without it the engine reports `onFlagsFailed` and stops.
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
pub unsafe fn init_flags(native: *mut c_void, settings_json: &str) -> Result<(), String> {
    let json = CString::new(settings_json).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; both buffers outlive the call.
    let rc = unsafe { cordial_init_flags(native, json.as_ptr(), err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `NativeGLInterface.readLocalFlags()` — the offline counterpart to the
/// network `ClientSettings` fetch. Not on the `ActivityNativeMain` chain
/// Cordial drives (its only dex caller is a different startup path), so
/// nothing else here calls it unless a caller in `bin/load/` does.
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
pub unsafe fn read_local_flags(native: *mut c_void) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `err` is a live buffer.
    let rc = unsafe { cordial_read_local_flags(native, err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `NativeGLInterface.nativeInitClientSettings(String, String, String)I` —
/// what the real app calls after fetching client settings itself. Cordial
/// *is* the host app in this architecture, so this is the legitimate
/// interface, not a workaround. Returns the engine's own `int` result
/// code, which is a better signal than anything printed to the log.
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
pub unsafe fn init_client_settings(native: *mut c_void, a: &str, b: &str, c: &str) -> Result<i32, String> {
    let ca = CString::new(a).map_err(|e| e.to_string())?;
    let cb = CString::new(b).map_err(|e| e.to_string())?;
    let cc = CString::new(c).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    let mut out: c_int = 0;
    // SAFETY: `native` is the exported JNI native; all buffers outlive the call.
    let rc = unsafe {
        cordial_init_client_settings(
            native,
            ca.as_ptr(),
            cb.as_ptr(),
            cc.as_ptr(),
            &mut out as *mut c_int,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(out)
    } else {
        Err(take_err(err))
    }
}

/// `NativeGLInterface.nativeInitClientSettingsCachedCompressed(...)I` —
/// hand the engine back the compressed flag cache it wrote itself.
///
/// Cordial has only ever used the plain three-string form, so every launch
/// has looked cold to the engine even with `flag_cache.dat` on disk beside
/// it. Returns the engine's own `int`, on the same reasoning as
/// [`init_client_settings`]: the result code is a better signal than the log.
#[allow(clippy::too_many_arguments)]
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn init_client_settings_cached_compressed(
    native: *mut c_void,
    data: &[u8],
    a: &str,
    b: &str,
    c: &str,
    when: i64,
    flag: bool,
) -> Result<i32, String> {
    let ca = CString::new(a).map_err(|e| e.to_string())?;
    let cb = CString::new(b).map_err(|e| e.to_string())?;
    let cc = CString::new(c).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    let mut out: c_int = 0;
    // SAFETY: `native` is the exported JNI native; every buffer outlives the
    // call, and `data` is copied into a Java array on the other side.
    let rc = unsafe {
        cordial_init_client_settings_cached_compressed(
            native,
            data.as_ptr(),
            data.len(),
            ca.as_ptr(),
            cb.as_ptr(),
            cc.as_ptr(),
            when,
            c_int::from(flag),
            &mut out as *mut c_int,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(out)
    } else {
        Err(take_err(err))
    }
}

/// `FlagJniInterface.nativeGetFInt(String, int)I` — ask the engine what a
/// flag actually holds, rather than inferring it from behaviour.
///
/// `fallback` comes back when the name is not a registered flag, so a
/// sentinel separates "the engine has this set to 0" from "the engine has
/// never heard of it". Cordial spent a session unable to tell those apart
/// for `FLogNativeDM`; see docs/analysis/flag-init.md §22.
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
pub unsafe fn get_fint(native: *mut c_void, name: &str, fallback: i32) -> Result<i32, String> {
    let cn = CString::new(name).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    let mut out: c_int = 0;
    // SAFETY: `native` is the exported JNI native; all buffers outlive the call.
    let rc = unsafe {
        cordial_get_fint(
            native,
            cn.as_ptr(),
            fallback as c_int,
            &mut out as *mut c_int,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(out)
    } else {
        Err(take_err(err))
    }
}

/// `NativeGLInterface.nativePostClientSettingsLoadedInitialization3(List)V`
/// — the finishing step of the client-settings handshake, called with an
/// empty `ArrayList`.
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
pub unsafe fn post_client_settings_loaded(native: *mut c_void) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: as above.
    let rc = unsafe { cordial_post_client_settings_loaded(native, err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `MainGameActivity.nativePreloadFlagOverrides(String)V` — takes whatever
/// JSON text is given and hands it straight through, so candidate shapes
/// can be compared by their effect on the flags verdict / JNI trace.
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
pub unsafe fn preload_flag_overrides(native: *mut c_void, json: &str) -> Result<(), String> {
    let cs = CString::new(json).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `cs`/`err` outlive the call.
    let rc =
        unsafe { cordial_preload_flag_overrides(native, cs.as_ptr(), err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}
