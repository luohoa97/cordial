use super::*;

/// `MainGameActivity.nativeAppBridgeSetInitParams` — where the service lives,
/// what the device is, and what the viewport looks like. The engine renders
/// its own app shell and draws nothing until it has these.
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
pub unsafe fn set_init_params(native: *mut c_void, assets: &str, width: i32, height: i32) -> Result<(), String> {
    let a = CString::new(assets).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `a` outlives the call.
    let rc = unsafe {
        cordial_set_init_params(native, a.as_ptr(), width, height, err.as_mut_ptr() as *mut c_char, err.len())
    };
    if rc == 0 {
        Ok(())
    } else {
        let end = err.iter().position(|&b| b == 0).unwrap_or(err.len());
        Err(String::from_utf8_lossy(&err[..end]).into_owned())
    }
}

/// `JNIAAssetManagerSetup.initNative` — hands the engine its asset manager.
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
pub unsafe fn asset_manager_init(native: *mut c_void) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `err` is a live buffer.
    let rc = unsafe { cordial_asset_manager_init(native, err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `LocalStorageManager.initStorageManagerNativeV3`.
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
pub unsafe fn storage_init(native: *mut c_void, a: &str, b: &str) -> Result<(), String> {
    let ca = CString::new(a).map_err(|e| e.to_string())?;
    let cb = CString::new(b).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: as above; both paths outlive the call.
    let rc = unsafe {
        cordial_storage_init(native, ca.as_ptr(), cb.as_ptr(), err.as_mut_ptr() as *mut c_char, err.len())
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `LocalStorageManager.initStorageManagerNativeV3(AssetManager, String, String)`
///
/// The engine's content store. See the C++ side for why this exists and what
/// about the two paths is still unestablished.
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
pub unsafe fn init_storage_manager(native: *mut c_void, a: &str, b: &str) -> Result<(), String> {
    let ca = CString::new(a).map_err(|e| e.to_string())?;
    let cb = CString::new(b).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; both buffers outlive the call.
    let rc = unsafe {
        cordial_init_storage_manager(native, ca.as_ptr(), cb.as_ptr(), err.as_mut_ptr() as *mut c_char, err.len())
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}
