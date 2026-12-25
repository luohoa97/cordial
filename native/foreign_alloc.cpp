// libc calls that hand the caller a heap block to free.
//
// The engine has its own allocator (mimalloc, docs/adr/ADR-040), not exported,
// so freeing a glibc pointer faults. Never produce a host allocation: report
// each function's documented allocation failure. `s_realpath` in
// `system_paths.cpp` does the same.
//
// Neither refusal has been seen to fire; both are guarded on **INFERRED**
// grounds, and the first eight are logged. `scanf`'s `%m` is deliberately not
// wrapped: no such format is in `libroblox.so`, and the family is hot.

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

/// `vasprintf`, which always allocates, so it fails with `ENOMEM`.
///
/// `*strp` is set to null, so a caller that ignores the return and frees it
/// frees null, not stack garbage.
///
/// The format is logged and the arguments are not: they are whatever the engine
/// was formatting.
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

/// `getcwd`. A null `buf` is the Linux and bionic extension that `malloc`s the
/// result, whatever `size` says, and is refused with `ENOMEM`. A caller's buffer
/// is forwarded untouched.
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
