use std::ffi::{c_char, c_int};

#[no_mangle]
extern "C" fn cordial_log(_level: c_int, _target: *const c_char, _message: *const c_char) {}

#[no_mangle]
extern "C" fn cordial_log_enabled(_level: c_int, _target: *const c_char) -> bool {
    false
}
