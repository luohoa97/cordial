//! `native/cordial_log.h`: C++ logs through the same subscriber and filter as
//! Rust (ADR-075).
//!
//! A `tracing` target is part of a callsite's static metadata, so a target
//! string arriving from C cannot be handed to it directly. Each known target
//! gets its own callsites here, five per target, one per level; anything else
//! is logged as `native` with its name at the front of the message.

use std::ffi::{c_char, c_int, CStr};

macro_rules! at_level {
    ($level:expr, $target:literal, $($arg:tt)+) => {
        match $level {
            1 => tracing::error!(target: $target, $($arg)+),
            2 => tracing::warn!(target: $target, $($arg)+),
            3 => tracing::info!(target: $target, $($arg)+),
            4 => tracing::debug!(target: $target, $($arg)+),
            _ => tracing::trace!(target: $target, $($arg)+),
        }
    };
}

macro_rules! enabled_at {
    ($level:expr, $target:literal) => {
        match $level {
            1 => tracing::enabled!(target: $target, tracing::Level::ERROR),
            2 => tracing::enabled!(target: $target, tracing::Level::WARN),
            3 => tracing::enabled!(target: $target, tracing::Level::INFO),
            4 => tracing::enabled!(target: $target, tracing::Level::DEBUG),
            _ => tracing::enabled!(target: $target, tracing::Level::TRACE),
        }
    };
}

macro_rules! targets {
    ($($t:literal),* $(,)?) => {
        fn log(level: c_int, target: &str, message: &str) {
            match target {
                $( $t => at_level!(level, $t, "{message}"), )*
                other => at_level!(level, "native", "{other}: {message}"),
            }
        }

        fn enabled(level: c_int, target: &str) -> bool {
            match target {
                $( $t => enabled_at!(level, $t), )*
                _ => enabled_at!(level, "native"),
            }
        }
    };
}

targets!(
    "engine",
    "audio",
    "input::text",
    "linker::paths",
    "linker::threads",
    "linker::dlopen",
    "linker::dlsym",
    "local_storage",
    "identity",
    "param_reads",
    "clipboard",
    "roblox",
    "startup",
    "jni",
    "linker",
    "bridge",
    "disk",
    "display",
    "input",
    "webview",
    "cordial",
);

/// `ptr` as text, or `or` if it is null.
///
/// # Safety
/// `ptr` must be a NUL-terminated C string valid for the call, or null.
unsafe fn text<'a>(ptr: *const c_char, or: &'static str) -> std::borrow::Cow<'a, str> {
    if ptr.is_null() {
        or.into()
    } else {
        // SAFETY: the caller's contract.
        unsafe { CStr::from_ptr(ptr) }.to_string_lossy()
    }
}

/// # Safety
/// `target` and `message` must be NUL-terminated C strings valid for the
/// call, or null.
#[no_mangle]
pub unsafe extern "C" fn cordial_log(level: c_int, target: *const c_char, message: *const c_char) {
    // SAFETY: the caller's contract.
    let (target, message) = unsafe { (text(target, "native"), text(message, "(null)")) };
    log(level, &target, &message);
}

/// Whether `cordial_log` at `level` for `target` would print, so C++ can skip
/// formatting a line nobody will see.
///
/// # Safety
/// As [`cordial_log`].
#[no_mangle]
pub unsafe extern "C" fn cordial_log_enabled(level: c_int, target: *const c_char) -> bool {
    // SAFETY: the caller's contract.
    enabled(level, &unsafe { text(target, "native") })
}
