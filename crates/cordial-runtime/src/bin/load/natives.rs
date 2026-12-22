//! Small helpers around calling the engine's exported JNI natives.

// `native/local_storage.cpp`'s two exported callers. Declared directly here
// rather than through `cordial_linker_sys::game_activity` -- that module is
// the usual home for a wrapper like this, and it was off limits to the task
// that added these two, on the reasoning that a crate several agents rely on
// as a stable interface should not gain new surface mid-session. The symbols
// still link in exactly the same way: `native/CMakeLists.txt` compiles
// `local_storage.cpp` into the same `libcordial_jni_shim.a`
// `cordial-linker-sys`'s `build.rs` already tells `cordial-run` to link, so a
// bare `extern "C"` here resolves at the same final link step every other
// wrapper in that crate does.
extern "C" {
    fn cordial_local_storage_set_platform_impl(
        f: *mut std::ffi::c_void,
        err: *mut std::os::raw::c_char,
        err_len: usize,
    ) -> std::os::raw::c_int;
    fn cordial_update_screen_orientation(
        f: *mut std::ffi::c_void,
        width: std::os::raw::c_int,
        height: std::os::raw::c_int,
        err: *mut std::os::raw::c_char,
        err_len: usize,
    ) -> std::os::raw::c_int;
}

fn take_c_err(err: Vec<u8>) -> String {
    let end = err.iter().position(|&b| b == 0).unwrap_or(err.len());
    String::from_utf8_lossy(&err[..end]).into_owned()
}

/// `ILocalStorageHandlerCore.setPlatformImpl(IPlatformLocalStorageHandler)`.
/// See `native/local_storage.cpp` for what the object handed over answers and
/// why the call is believed to be static.
pub(crate) fn local_storage_set_platform_impl(f: *mut std::ffi::c_void) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `f` is the exported JNI native the caller resolved by name;
    // `err` is a live buffer for the duration of this call.
    let rc =
        unsafe { cordial_local_storage_set_platform_impl(f, err.as_mut_ptr() as *mut std::os::raw::c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_c_err(err))
    }
}

/// `NativeInputInterface.nativeUpdateScreenOrientation(I)V` -- the one call
/// `docs/analysis/flag-init.md` §16 found mocktail makes between
/// `initializeNativeCode` and the settings handshake that Cordial did not.
pub(crate) fn update_screen_orientation(f: *mut std::ffi::c_void, width: i32, height: i32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: as above.
    let rc = unsafe {
        cordial_update_screen_orientation(f, width, height, err.as_mut_ptr() as *mut std::os::raw::c_char, err.len())
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_c_err(err))
    }
}

/// Say whether this build exports an optional native, and what a player loses
/// if it does not. A warning only then: a missing one is a feature gone.
pub(crate) fn report_native(name: &str, exported: bool, lost: &str) {
    if exported {
        tracing::debug!(target: "startup", "{name} resolved");
    } else {
        tracing::warn!(target: "startup", "{name} is not exported by this build; {lost}");
    }
}
