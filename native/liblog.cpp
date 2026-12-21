// Android's liblog, implemented against the client's log subscriber: every
// call becomes a `CORDIAL_LOG` line under target `engine` (ADR-075).
//
// This is the single most valuable thing in the runtime layer to get working
// early. Roblox narrates its own startup through it, so every later failure
// comes with the client's own account of what it was doing — which is otherwise
// unavailable, since nothing else in the process can say anything.
//
// An early spec (§9a) put `onJoin`, `onLeave` and `onLogLine` in the plugin
// event schema and said they were parsed from exactly this stream. None of the
// three exists. `cordial_plugins::core_events::ALL` is a closed table of five
// names, none of them these, and nothing anywhere parses this stream for them.
//
// Corrected rather than deleted because the claim stood here long enough to be
// believed, and was repeated into two design documents from this comment. The
// parsing that would make something like it true is being written against the
// engine's own log file instead -- `cordial_runtime::bloxstrap_rpc` reads
// `appData/logs/*_Player_*.log`, which is a file with a settled format, and
// not this stderr channel, whose shape is Cordial's own narration.
//
// Written in C++ rather than Rust because three of the six entry points are
// variadic, and forwarding a C variadic to a real `vsnprintf` is the one thing
// C does better here.

#include "cordial_log.h"

#include <cstdarg>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <cstddef>

extern "C" {

// android/log.h priorities.
enum {
    ANDROID_LOG_UNKNOWN = 0,
    ANDROID_LOG_DEFAULT,
    ANDROID_LOG_VERBOSE,
    ANDROID_LOG_DEBUG,
    ANDROID_LOG_INFO,
    ANDROID_LOG_WARN,
    ANDROID_LOG_ERROR,
    ANDROID_LOG_FATAL,
    ANDROID_LOG_SILENT,
};

} // extern "C"

namespace {

/// The `CORDIAL_LOG` level (ADR-075) for an Android priority, under target
/// `engine`. The filter's default is `engine=debug`.
///
/// **The default was INFO, and that cost a whole investigation.** The comment
/// here used to say Roblox is extremely chatty at VERBOSE and DEBUG and that
/// INFO "keeps the useful half". The chattiness claim is wrong for DEBUG:
/// measured on a landing-page run, INFO prints 872 lines and DEBUG prints 960
/// — eighty-seven more, not a flood. What those eighty-seven contained was
/// `nativeInitializeNativeFlags: Registered Flag Provider ID from Java: 0` and
/// `flagCount = 139`, the two lines that tell you the flag provider registered
/// exactly as the real client's Waydroid capture shows it registering.
///
/// Because they were hidden, their absence was read as Cordial failing to
/// register a flag provider at all, and `docs/analysis/flag-init.md` §41 had to
/// warn in writing against building on that absence before someone did. This
/// project has mistaken an absence for evidence nine times; a logger whose
/// default silently drops a whole severity is a machine for producing the tenth.
///
/// VERBOSE is still off by default, and that one is genuinely chatty:
/// `CORDIAL_LOG=engine=trace` shows it.
int level_of(int prio) {
    switch (prio) {
        case ANDROID_LOG_VERBOSE: return CORDIAL_LOG_TRACE;
        case ANDROID_LOG_DEBUG:   return CORDIAL_LOG_DEBUG;
        case ANDROID_LOG_WARN:    return CORDIAL_LOG_WARN;
        case ANDROID_LOG_ERROR:
        case ANDROID_LOG_FATAL:   return CORDIAL_LOG_ERROR;
        default:                  return CORDIAL_LOG_INFO;
    }
}

/// One engine log call, through the client's subscriber as target `engine`,
/// which stamps it. The tag leads the message; the buffer id is ignored.
void emit(int prio, const char* tag, const char* text) {
    int level = level_of(prio);
    if (!cordial_log_enabled(level, "engine")) {
        return;
    }
    char line[4200];
    snprintf(line, sizeof(line), "%s: %s", tag ? tag : "(no tag)", text ? text : "(null)");
    cordial_log(level, "engine", line);
}

int __android_log_write(int prio, const char* tag, const char* text) {
    emit(prio, tag, text);
    return 1;
}

int __android_log_buf_write(int /*bufID*/, int prio, const char* tag, const char* text) {
    // Android routes to main/radio/system/crash buffers. One stream is fine here;
    // nothing downstream distinguishes them.
    emit(prio, tag, text);
    return 1;
}

int __android_log_vprint(int prio, const char* tag, const char* fmt, va_list ap) {
    char buf[4096];
    vsnprintf(buf, sizeof(buf), fmt, ap);
    emit(prio, tag, buf);
    return 1;
}

int __android_log_print(int prio, const char* tag, const char* fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int rc = __android_log_vprint(prio, tag, fmt, ap);
    va_end(ap);
    return rc;
}

/// bionic's fatal-assertion path. It does not return, and it must not: as a stub
/// returning 0 a failed assertion continues with state its author already
/// declared invalid, and the eventual crash points somewhere unrelated.
void __android_log_assert(const char* cond, const char* tag, const char* fmt, ...) {
    char buf[4096];
    if (fmt) {
        va_list ap;
        va_start(ap, fmt);
        vsnprintf(buf, sizeof(buf), fmt, ap);
        va_end(ap);
    } else {
        snprintf(buf, sizeof(buf), "assertion failed: %s", cond ? cond : "(unknown)");
    }
    fprintf(stderr, "\n*** Roblox fatal assertion ***\n");
    fprintf(stderr, "    tag:       %s\n", tag ? tag : "(no tag)");
    fprintf(stderr, "    condition: %s\n", cond ? cond : "(none)");
    fprintf(stderr, "    message:   %s\n", buf);
    abort();
}

/// Where bionic stashes a message for the crash reporter to pick up. There is no
/// crash reporter here, so printing it is strictly more useful.
void android_set_abort_message(const char* msg) {
    fprintf(stderr, "[abort-message] %s\n", msg ? msg : "(null)");
}

} // namespace

/// Table of everything above, for the Rust symbol table to install.
///
/// The functions have internal linkage on purpose. Cordial links the AOSP bionic
/// linker into the same binary and it defines `__android_log_write` and
/// `android_set_abort_message` for its own logging; exporting a second copy is a
/// duplicate-symbol error. Roblox never resolves these by name through the host
/// linker anyway — they reach it through this table and Cordial's virtual
/// `liblog.so`, which is the only path that matters.
extern "C" struct CordialSymbol {
    const char* name;
    void* addr;
};

extern "C" const CordialSymbol* cordial_liblog_symbols(size_t* count) {
    static const CordialSymbol table[] = {
        {"__android_log_write", (void*)&__android_log_write},
        {"__android_log_buf_write", (void*)&__android_log_buf_write},
        {"__android_log_print", (void*)&__android_log_print},
        {"__android_log_vprint", (void*)&__android_log_vprint},
        {"__android_log_assert", (void*)&__android_log_assert},
        {"android_set_abort_message", (void*)&android_set_abort_message},
    };
    *count = sizeof(table) / sizeof(table[0]);
    return table;
}
