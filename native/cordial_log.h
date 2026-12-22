// C++ logs through the client's one subscriber and its `CORDIAL_LOG` filter
// (ADR-075). Both functions are defined in Rust, in
// `crates/cordial-runtime/src/log_ffi.rs`; a test executable that compiles a
// file using them without the runtime has to supply its own.
//
// A target the Rust side does not list is logged as `native`, with its name at
// the front of the message, so add a new target there as well as here.
#pragma once

#include <cstdarg>
#include <cstdio>

enum {
    CORDIAL_LOG_ERROR = 1,
    CORDIAL_LOG_WARN = 2,
    CORDIAL_LOG_INFO = 3,
    CORDIAL_LOG_DEBUG = 4,
    CORDIAL_LOG_TRACE = 5,
};

extern "C" void cordial_log(int level, const char* target, const char* message);
extern "C" bool cordial_log_enabled(int level, const char* target);

// printf-style, and formats nothing unless the line would print.
__attribute__((format(printf, 3, 4))) inline void cordial_logf(int level, const char* target,
                                                               const char* fmt, ...) {
    if (!cordial_log_enabled(level, target)) {
        return;
    }
    char buf[4096];
    va_list ap;
    va_start(ap, fmt);
    vsnprintf(buf, sizeof(buf), fmt, ap);
    va_end(ap);
    cordial_log(level, target, buf);
}
