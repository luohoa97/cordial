use std::ffi::{c_char, c_int, c_void, CString};

mod ffi;
use ffi::*;

mod account;
mod appbridge;
mod device;
mod flags;
mod gamepad;
mod input;
mod lifecycle;
mod natives;
mod progress;
mod services;
mod text;

pub use account::*;
pub use appbridge::*;
pub use device::*;
pub use flags::*;
pub use gamepad::*;
pub use input::*;
pub use lifecycle::*;
pub use natives::*;
pub use progress::*;
pub use services::*;
pub use text::*;

#[cfg(test)]
mod tests;

/// The NUL-terminated message a native shim left in its error buffer.
pub fn take_err(err: impl AsRef<[u8]>) -> String {
    let err = err.as_ref();
    let end = err.iter().position(|&b| b == 0).unwrap_or(err.len());
    String::from_utf8_lossy(&err[..end]).into_owned()
}
