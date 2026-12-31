use std::ffi::{c_char, c_int, c_void, CString};

unsafe extern "C" {
    fn cordial_jni_create_vm() -> *mut c_void;
    fn cordial_jni_env() -> *mut c_void;
    fn cordial_jni_debug_enabled() -> c_int;
    fn cordial_jni_dump_classes(path: *const c_char) -> c_int;
    fn cordial_jni_call_onload(f: *mut c_void, err: *mut c_char, err_len: usize) -> c_int;
    fn cordial_jni_push_local_frame() -> c_int;
    fn cordial_jni_pop_local_frame();
    fn cordial_jni_local_refs() -> usize;
}

/// Frees, on drop, the local references the calling thread made since
/// [`local_frame`]. For a thread that loops calling into the engine, where
/// nothing else ever does.
pub struct LocalFrame {
    pushed: bool,
    /// The frame belongs to the thread that pushed it.
    _not_send: std::marker::PhantomData<*const ()>,
}

pub fn local_frame() -> LocalFrame {
    // SAFETY: takes no pointers, and answers zero when there is no VM.
    let pushed = unsafe { cordial_jni_push_local_frame() } != 0;
    LocalFrame { pushed, _not_send: std::marker::PhantomData }
}

impl Drop for LocalFrame {
    fn drop(&mut self) {
        if self.pushed {
            // SAFETY: pairs with the push above, on the same thread.
            unsafe { cordial_jni_pop_local_frame() }
        }
    }
}

/// How many local references the calling thread holds.
pub fn local_refs() -> usize {
    // SAFETY: takes no pointers, and answers zero when there is no VM.
    unsafe { cordial_jni_local_refs() }
}

/// Call Roblox's `JNI_OnLoad` with the process JavaVM.
///
/// A C++ exception is caught on the far side: one crossing the FFI boundary is
/// an unexplained core dump.
///
/// # Safety
///
/// `f` must be the live `JNI_OnLoad` export of a `libroblox.so` that Cordial has
/// `dlopen`'d and never `dlclose`s, resolved with [`crate::Library::symbol`] or
/// the module-level dlsym equivalent. Nothing here can check that it is not a
/// stale or wrong pointer.
pub unsafe fn call_on_load(f: *mut c_void) -> Result<i32, String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `f` is libroblox's JNI_OnLoad export; `err` is a live buffer of
    // the length passed alongside it.
    let rc = unsafe { cordial_jni_call_onload(f, err.as_mut_ptr() as *mut c_char, err.len()) };
    match rc {
        -1 => Err("no JavaVM, or JNI_OnLoad not found".into()),
        -2 | -3 => {
            let end = err.iter().position(|&b| b == 0).unwrap_or(err.len());
            Err(String::from_utf8_lossy(&err[..end]).into_owned())
        }
        v => Ok(v),
    }
}

/// Create the process's `JavaVM`. Returns `None` if one already exists.
pub fn create_vm() -> Option<*mut c_void> {
    // SAFETY: the VM is process-global and owned by the shim.
    let vm = unsafe { cordial_jni_create_vm() };
    (!vm.is_null()).then_some(vm)
}

/// The calling thread's `JNIEnv*`.
pub fn env() -> Option<*mut c_void> {
    // SAFETY: returns null when no VM exists, which is checked.
    let env = unsafe { cordial_jni_env() };
    (!env.is_null()).then_some(env)
}

/// Whether `libjnivm` was built with `JNI_DEBUG` (`CORDIAL_JNI_DEBUG=1`),
/// which [`dump_classes`] requires.
pub fn debug_enabled() -> bool {
    // SAFETY: returns a compile-time constant integer.
    unsafe { cordial_jni_debug_enabled() != 0 }
}

/// Write C++ stubs for every Java class and method the native code reached
/// for. This is the observed Phase 2 backlog.
pub fn dump_classes(path: &str) -> Result<(), String> {
    let c = CString::new(path).map_err(|e| e.to_string())?;
    // SAFETY: `c` is a valid NUL-terminated path for the duration of the call.
    match unsafe { cordial_jni_dump_classes(c.as_ptr()) } {
        0 => Ok(()),
        -1 => Err("no JavaVM has been created".into()),
        -2 => Err("libjnivm was built without JNI_DEBUG; rebuild with CORDIAL_JNI_DEBUG=1".into()),
        n => Err(format!("class dump failed ({n})")),
    }
}
