use super::*;

/// Install what `GameActivity.bootstrapTheApp()` runs.
///
/// The engine calls that method from inside `initializeNativeCode` and reads
/// its flags verdict on the next line, so this has to be installed before
/// [`init`] rather than after it. Delivering the settings after
/// `initializeNativeCode` returned is what Cordial did for months, and it is
/// why the verdict was always `onFlagsFailed` no matter what the document
/// contained: the engine had already asked and been told nothing.
///
/// Passing `None` restores the previous behaviour, which is the control for
/// any measurement of this.
pub fn set_bootstrap(f: Option<extern "C" fn()>) {
    // SAFETY: stores a function pointer the C++ side only ever reads.
    unsafe { cordial_set_bootstrap(f) }
}

/// Drive the Activity lifecycle and hand the engine its surface.
pub fn start(handle: i64, width: i32, height: i32, format: i32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `handle` came from `initialize`; `err` is a live buffer.
    let rc = unsafe {
        cordial_game_activity_start(handle, width, height, format, err.as_mut_ptr() as *mut c_char, err.len())
    };
    if rc == 0 {
        Ok(())
    } else {
        let end = err.iter().position(|&b| b == 0).unwrap_or(err.len());
        Err(String::from_utf8_lossy(&err[..end]).into_owned())
    }
}

/// One of `JNIActivityLifecycleCallbacks`' natives. The engine stores
/// per-Activity context — including the JNI environment it later reaches
/// through — as these fire.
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
pub unsafe fn activity_lifecycle(native: *mut c_void, activity: &str) -> Result<(), String> {
    let a = CString::new(activity).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `a` outlives the call.
    let rc = unsafe { cordial_activity_lifecycle(native, a.as_ptr(), err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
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
pub unsafe fn initialize(
    native: *mut c_void,
    internal_path: &str,
    obb_path: &str,
    external_path: &str,
) -> Result<i64, String> {
    let internal = CString::new(internal_path).map_err(|e| e.to_string())?;
    let obb = CString::new(obb_path).map_err(|e| e.to_string())?;
    let external = CString::new(external_path).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];

    // SAFETY: `native` is libroblox's initializeNativeCode export; the paths
    // outlive the call. The shim takes the JNI environment from the VM
    // itself — Rust cannot name `jnivm::ENV` and must not pretend to.
    let handle = unsafe {
        cordial_game_activity_init(
            native,
            internal.as_ptr(),
            obb.as_ptr(),
            external.as_ptr(),
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };

    if handle == 0 {
        let end = err.iter().position(|&b| b == 0).unwrap_or(err.len());
        let msg = String::from_utf8_lossy(&err[..end]).into_owned();
        Err(if msg.is_empty() { "initializeNativeCode returned a null handle".into() } else { msg })
    } else {
        Ok(handle)
    }
}

/// One `GameActivity` native shaped `(J)V` — `onPauseNative`,
/// `onStopNative`, `onSurfaceDestroyedNative`, and `terminateNativeCode`
/// at teardown. `Ok(None)` when `native_name` was never registered —
/// treated as "did not happen" rather than an error, matching
/// `touch`/`key`'s convention.
pub fn lifecycle(handle: i64, native_name: &str) -> Result<Option<()>, String> {
    let name = CString::new(native_name).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `handle` came from `initialize`; `name`/`err` outlive the call.
    let rc = unsafe {
        cordial_game_activity_lifecycle(handle, name.as_ptr(), err.as_mut_ptr() as *mut c_char, err.len())
    };
    match rc {
        0 => Ok(Some(())),
        -2 => Ok(None),
        _ => Err(take_err(err)),
    }
}

/// Every native the engine has registered on `class_name`, and where each
/// points, or an empty list when it has registered none.
///
/// **This answers a question that has been argued rather than looked up.**
/// A native registered through `RegisterNatives` never appears in `nm -D`,
/// so an exported-symbol table says nothing about whether the engine drives
/// a class -- and `docs/analysis/handover.md` concluded for weeks that voice chat's
/// downlink "cannot be written" from exactly that absence. Cordial has
/// depended on the distinction since `terminateNativeCode` (see
/// `native/game_activity.cpp`) without being able to see it.
///
/// The pointer is reported beside the name because "registered" and
/// "registered to something real" are different claims.
pub fn registered_natives(class_name: &str) -> String {
    let Ok(c) = CString::new(class_name) else {
        return String::new();
    };
    let mut buf = vec![0u8; 8192];
    // SAFETY: both buffers outlive the call and their lengths are passed.
    let n = unsafe { cordial_registered_natives(c.as_ptr(), buf.as_mut_ptr() as *mut c_char, buf.len()) };
    if n < 0 {
        return String::new();
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

/// Re-drive `onSurfaceChangedNative` after the host window is resized.
pub fn surface_resized(handle: i64, format: i32, width: i32, height: i32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `err` outlives the call.
    let rc = unsafe {
        cordial_game_activity_surface_resized(
            handle,
            format,
            width,
            height,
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

pub fn window_focus(handle: i64, focused: bool) -> Result<Option<()>, String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `handle` came from `initialize`; `err` is a live buffer.
    let rc = unsafe {
        cordial_game_activity_window_focus(
            handle,
            if focused { 1 } else { 0 },
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    match rc {
        0 => Ok(Some(())),
        -2 => Ok(None),
        _ => Err(take_err(err)),
    }
}

/// `onSurfaceRedrawNeededNative` — the "repaint now" nudge, driven from
/// X11 `Expose`.
pub fn surface_redraw_needed(handle: i64) -> Result<Option<()>, String> {
    let mut err = vec![0u8; 512];
    // SAFETY: as above.
    let rc =
        unsafe { cordial_game_activity_surface_redraw_needed(handle, err.as_mut_ptr() as *mut c_char, err.len()) };
    match rc {
        0 => Ok(Some(())),
        -2 => Ok(None),
        _ => Err(take_err(err)),
    }
}

/// `GameActivity.setInputConnectionNative` — hands the engine the
/// `InputConnection` it will later call `setState`/`setSoftKeyboardActive`/
/// `restartInput` on. Meant to be driven once, early (see the call site in
/// `bin/load/`), not per frame — a second call would construct and register a
/// second `InputConnection` C++ side, but the engine keeps calling back on
/// whichever one it saw first, so nothing after the first call would ever
/// be reached anyway.
pub fn set_input_connection(handle: i64) -> Result<Option<()>, String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `err` outlives the call.
    let rc =
        unsafe { cordial_game_activity_set_input_connection(handle, err.as_mut_ptr() as *mut c_char, err.len()) };
    match rc {
        0 => Ok(Some(())),
        -2 => Ok(None),
        _ => Err(take_err(err)),
    }
}
