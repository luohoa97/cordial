use std::cell::RefCell;
use std::ffi::{c_char, c_int, CStr};

thread_local! {
    /// The last line logged on this thread, for a test to read back.
    pub(crate) static LAST: RefCell<String> = const { RefCell::new(String::new()) };
}

#[unsafe(no_mangle)]
extern "C" fn cordial_log(_level: c_int, _target: *const c_char, message: *const c_char) {
    // SAFETY: the native side passes a NUL-terminated buffer of its own.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy().into_owned();
    LAST.with_borrow_mut(|last| *last = text);
}

#[unsafe(no_mangle)]
extern "C" fn cordial_log_enabled(_level: c_int, _target: *const c_char) -> bool {
    true
}
