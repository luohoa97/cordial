// libc calls that hand the caller a heap block and expect the caller to free it.
//
// The engine links its own allocator (mimalloc, docs/adr/ADR-040) and imports no
// `malloc` or `free`, so freeing a glibc pointer faults. `s_realpath` in
// `system_paths.cpp` is the same fix. The engine's allocator is not exported, so
// the only safe move is never to produce a host allocation and to report each
// function's documented allocation failure.
//
// Neither refusal here has been seen to fire; both are guarded on **INFERRED**
// grounds, and the first eight refusals are logged. `scanf`'s `%m` also allocates
// and is deliberately not wrapped: no such format is in `libroblox.so`, and the
// variadic family is on a hot path.

#include "cordial_log.h"

#include <atomic>
#include <cerrno>
#include <cstdarg>
#include <cstddef>
#include <cstdio>
#include <unistd.h>

namespace {

/// How many refusals of each kind reach the log. Enough to show that a code
/// path is live and what it asked for; not enough to flood stderr if the engine
/// calls one in a loop.
constexpr int kLogLimit = 8;

std::atomic<int> g_vasprintf_logged{0};
std::atomic<int> g_getcwd_logged{0};

bool may_log(std::atomic<int>& counter) {
    return counter.fetch_add(1, std::memory_order_relaxed) < kLogLimit;
}

} // namespace

extern "C" {

/// `vasprintf`, which always allocates its result and so has no form the engine
/// can be given safely.
///
/// glibc documents failure as "-1, and the contents of `*strp` are undefined",
/// with `ENOMEM` for an allocation that was not possible, which is precisely the
/// case. `*strp` is set to null rather than left alone: a caller that ignores
/// the return and frees it anyway then frees null, where an untouched stack slot
/// would be freed as garbage.
///
/// The format is logged and the arguments are not: the arguments are whatever
/// the engine was formatting, and a log line is the wrong place for them.
int cordial_vasprintf(char** strp, const char* fmt, va_list ap) {
    (void)ap;
    if (strp) {
        *strp = nullptr;
    }
    if (may_log(g_vasprintf_logged)) {
        cordial_logf(CORDIAL_LOG_WARN, "linker",
                     "vasprintf(fmt=\"%.80s\") refused with ENOMEM: a glibc block "
                     "cannot be freed by the engine's allocator (this path was inferred "
                     "unreachable, and has now been reached)",
                     fmt ? fmt : "(null)");
    }
    errno = ENOMEM;
    return -1;
}

/// `getcwd`, whose caller-buffer form is forwarded untouched.
///
/// A null `buf` is the Linux and bionic extension in which the library
/// `malloc`s the result, and that is the form refused. `size` is ignored for it:
/// zero means "as large as needed" and any other value means "this large", and
/// both allocate.
///
/// `ENOMEM` is the errno `getcwd` is documented to set when it could not
/// allocate the buffer for this form, so a caller that inspects it reads the
/// truth about what did not happen. A non-null buffer keeps every glibc result,
/// including `EINVAL` for a zero size and `ERANGE` for one that is too small.
char* cordial_getcwd(char* buf, size_t size) {
    if (!buf) {
        if (may_log(g_getcwd_logged)) {
            cordial_logf(CORDIAL_LOG_WARN, "linker",
                         "getcwd(NULL, %zu) refused with ENOMEM: a glibc block cannot "
                         "be freed by the engine's allocator (this path was inferred unreachable, "
                         "and has now been reached)",
                         size);
        }
        errno = ENOMEM;
        return nullptr;
    }
    return ::getcwd(buf, size);
}

struct CordialAllocSymbol {
    const char* name;
    void* addr;
};

const CordialAllocSymbol* cordial_alloc_symbols(size_t* count) {
    static const CordialAllocSymbol table[] = {
        {"vasprintf", reinterpret_cast<void*>(&cordial_vasprintf)},
        {"getcwd", reinterpret_cast<void*>(&cordial_getcwd)},
    };
    *count = sizeof(table) / sizeof(table[0]);
    return table;
}

} // extern "C"
