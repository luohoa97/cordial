// Android's `/system` tree, served from a directory Cordial owns.
//
// The engine asks for paths like `/system/fonts/NotoSansCJK-Regular.ttc`. With no
// `/system`, it turns the failed lookup into an *empty* path and throws during
// startup: `RBXCRASH: UnhandledException (St13runtime_error Path does not exist:
// "")`.
//
// Serving it is part of what an Android runtime owes the code it hosts. Cordial
// owns the symbol table, so the redirect is at the libc boundary. C++ because
// `open` is variadic.

#include <atomic>
#include <cstdarg>
#include <cstddef>
#include <cstdio>
#include <cstring>
#include <cstdlib>

#include <cerrno>
#include <dirent.h>
#include <sys/syscall.h>
#include <fcntl.h>
#include <limits.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <cstdint>
#include <unistd.h>

#include "cordial_log.h"

namespace {

/// The host directory standing in for `/system`. Set once from Rust before the
/// engine runs; empty means "no redirect", which leaves every call untouched.
char g_root[PATH_MAX];
size_t g_root_len = 0;

/// `CORDIAL_LOG=linker::paths=trace`, pushed in from Rust by
/// `cordial_set_path_trace` so an untraced call costs one bool. Every function here is fixed-arity except `open`,
/// which is forwarded properly, so this is safe to leave on — unlike
/// `CORDIAL_TRACE=1`, which wraps variadics with fixed-arity declarations and
/// makes the engine abort.
///
/// These wrappers are the only place the path calls are intercepted. An earlier
/// version had a second set in `trace.rs`; because both landed in the same
/// symbol map the tracing copy silently won and the redirect never ran, which
/// looked exactly like the redirect not working.
bool g_trace = false;

void trace(const char* call, const char* path, const char* result) {
    if (!g_trace) {
        return;
    }
    // The thread id is not decoration: Roblox spreads this work over twenty-odd
    // threads, and a single interleaved log invites reading two unrelated calls
    // as cause and effect.
    cordial_logf(CORDIAL_LOG_TRACE, "linker::paths", "tid=%ld %s(\"%s\") = %s",
                 (long)::syscall(SYS_gettid), call, path ? path : "(null)", result);
}

void trace_i(const char* call, const char* path, long r) {
    if (!g_trace) {
        return;
    }
    char b[32];
    std::snprintf(b, sizeof b, "%ld", r);
    trace(call, path, b);
}

/// Rewrite `/system/<rest>` to `<root>/<rest>`.
///
/// Returns null when the path is not under `/system`, which is the overwhelming
/// majority of calls — the cost on that path is one `strncmp`.
const char* remap(const char* path, char* buf, size_t n) {
    if (!path || g_root_len == 0) {
        return nullptr;
    }
    if (std::strncmp(path, "/system/", 8) != 0) {
        return nullptr;
    }
    // `path + 7` keeps the separator, so the result is `<root>/fonts/...`.
    int w = std::snprintf(buf, n, "%s%s", g_root, path + 7);
    if (w < 0 || static_cast<size_t>(w) >= n) {
        return nullptr;
    }
    return buf;
}

/// The asset overlay resolver, `cordial_overlay_resolve` in `android/asset.rs`. A
/// pointer rather than an `extern` reference because this file is also linked into
/// targets without `cordial-runtime`.
using OverlayResolver = int (*)(const char*, int, char*, size_t);
std::atomic<OverlayResolver> g_overlay{nullptr};

/// Whether an overlay answers `path`, written to `buf`. Keeps `errno`: the lookup
/// may touch the filesystem, and the caller's call has not happened yet.
bool overlaid(const char* path, bool write, char* buf, size_t n) {
    const OverlayResolver resolve = g_overlay.load(std::memory_order_relaxed);
    if (!resolve || !path) {
        return false;
    }
    const int saved = errno;
    const int hit = resolve(path, write, buf, n);
    errno = saved;
    return hit != 0;
}

/// The path a call should actually use: the `/system` stand-in, else an overlay
/// file, else the path as given. Every wrapper but `realpath` goes through here,
/// so that a size and the bytes cannot come from different files (ADR-021).
const char* redirect(const char* path, bool write, char* buf, size_t n) {
    if (const char* system = remap(path, buf, n)) {
        return system;
    }
    return overlaid(path, write, buf, n) ? buf : path;
}

#define REDIRECT(path, write)  \
    char _buf[PATH_MAX];       \
    const char* real = redirect(path, write, _buf, sizeof _buf)

int s_stat(const char* path, struct stat* out) {
    REDIRECT(path, false);
    int r = ::stat(real, out);
    trace_i("stat", real, r);
    return r;
}

int s_lstat(const char* path, struct stat* out) {
    REDIRECT(path, false);
    int r = ::lstat(real, out);
    trace_i("lstat", real, r);
    return r;
}

int s_access(const char* path, int mode) {
    REDIRECT(path, (mode & W_OK) != 0);
    int r = ::access(real, mode);
    trace_i("access", real, r);
    return r;
}

DIR* s_opendir(const char* path) {
    REDIRECT(path, false);
    DIR* d = ::opendir(real);
    trace(d ? "opendir" : "opendir!", real, d ? "ok" : "null");
    return d;
}

/// The one wrapper that never answers with the overlay's location. The engine
/// would hold a path outside the asset folder, where a later write is no longer
/// recognised as an asset write and lands on the plugin's file. So it answers for
/// the original, and for a name only an overlay has, with the path as asked.
char* s_realpath(const char* path, char* resolved) {
    char system[PATH_MAX];
    const char* remapped = remap(path, system, sizeof system);
    const char* real = remapped ? remapped : path;
    // glibc's `realpath(path, NULL)` `malloc`s the result for the caller to free. The
    // engine frees with its own statically linked allocator (mimalloc), which faults on a
    // pointer it never issued. Its `malloc` is not exported, so the only safe move is
    // never to make the host allocation: resolve into a stack buffer for the trace and
    // report failure, which callers of this form must handle.
    //
    // `vasprintf` and `getcwd(NULL, n)` get the same treatment in foreign_alloc.cpp.
    char tmp[PATH_MAX];
    char* out = resolved ? resolved : tmp;
    const int saved = errno;
    char* r = ::realpath(real, out);
    char overlay[PATH_MAX];
    if (!r && errno == ENOENT && !remapped && overlaid(path, false, overlay, sizeof overlay)) {
        std::snprintf(out, PATH_MAX, "%s", path);
        errno = saved;
        r = out;
    }
    if (!resolved) {
        trace("realpath", real, r ? r : "null (unsupported: no caller buffer)");
        errno = r ? ENOTSUP : errno;
        return nullptr;
    }
    trace("realpath", real, r ? r : "null");
    return r;
}

ssize_t s_readlink(const char* path, char* buf, size_t n) {
    REDIRECT(path, false);
    ssize_t r = ::readlink(real, buf, n);
    trace_i("readlink", real, (long)r);
    return r;
}

FILE* s_fopen(const char* path, const char* mode) {
    REDIRECT(path, mode && std::strpbrk(mode, "wa+"));
    FILE* f = ::fopen(real, mode);
    trace("fopen", real, f ? "ok" : "null");
    return f;
}

/// Mirrors `is_write_intent` in `android/asset.rs`.
bool is_write(int flags) {
    return (flags & O_ACCMODE) != O_RDONLY || (flags & (O_CREAT | O_TRUNC | O_APPEND)) != 0;
}

/// `open` is variadic: the mode argument exists only for `O_CREAT`/`O_TMPFILE`.
/// Reading it unconditionally would walk the register save area for an argument
/// the caller never pushed, which is the mistake that makes `CORDIAL_TRACE=1`
/// abort the engine.
int s_open(const char* path, int flags, ...) {
    unsigned mode = 0;
    if (flags & (O_CREAT | O_TMPFILE)) {
        va_list ap;
        va_start(ap, flags);
        mode = va_arg(ap, unsigned);
        va_end(ap);
    }
    REDIRECT(path, is_write(flags));
    int r = ::open(real, flags, mode);
    trace_i("open", real, r);
    return r;
}

/// What bionic's FORTIFY makes of an `open` with no mode, and most of the engine's
/// opens. Left to glibc it read the original after `stat` had answered for the overlay.
int s_open_2(const char* path, int flags) {
    REDIRECT(path, is_write(flags));
    int r = ::open(real, flags);
    trace_i("__open_2", real, r);
    return r;
}

/// `statvfs`, redirected for two reasons.
///
/// **Path translation**, like every other path-taking call. A call missing from
/// the table is also missing from `CORDIAL_TRACE_PATHS=1`, so absence there proves
/// nothing.
///
/// **Struct layouts differ.** glibc inserts an `int __f_unused` after `f_fsid`, so
/// bionic code reading `f_flag` (`ST_RDONLY`) gets padding. Fill the bionic shape
/// by hand.
struct bionic_statvfs {
    unsigned long f_bsize;
    unsigned long f_frsize;
    unsigned long f_blocks;
    unsigned long f_bfree;
    unsigned long f_bavail;
    unsigned long f_files;
    unsigned long f_ffree;
    unsigned long f_favail;
    unsigned long f_fsid;
    unsigned long f_flag;
    unsigned long f_namemax;
    uint32_t __f_reserved[6];
};

int s_statvfs(const char* path, bionic_statvfs* out) {
    REDIRECT(path, false);
    struct ::statvfs host {};
    const int r = ::statvfs(real, &host);
    trace_i("statvfs", real, r);
    if (r == 0 && out) {
        *out = bionic_statvfs{};
        out->f_bsize = host.f_bsize;
        out->f_frsize = host.f_frsize;
        out->f_blocks = host.f_blocks;
        out->f_bfree = host.f_bfree;
        out->f_bavail = host.f_bavail;
        out->f_files = host.f_files;
        out->f_ffree = host.f_ffree;
        out->f_favail = host.f_favail;
        out->f_fsid = host.f_fsid;
        out->f_flag = host.f_flag;
        out->f_namemax = host.f_namemax;
    }
    return r;
}

#undef REDIRECT

} // namespace

extern "C" struct CordialSystemSymbol {
    const char* name;
    void* addr;
};

/// Point the redirect at a host directory. Passing null or "" disables it.
extern "C" void cordial_set_system_root(const char* root) {
    if (!root || !*root) {
        g_root_len = 0;
        g_root[0] = '\0';
        return;
    }
    std::snprintf(g_root, sizeof g_root, "%s", root);
    g_root_len = std::strlen(g_root);
    // A trailing slash would produce `<root>//fonts`, which works but reads
    // badly in a trace, and would break a later exact-prefix comparison.
    while (g_root_len > 1 && g_root[g_root_len - 1] == '/') {
        g_root[--g_root_len] = '\0';
    }
}

/// Register the asset overlay resolver.
extern "C" void cordial_set_overlay_resolver(int (*resolve)(const char*, int, char*, size_t)) {
    g_overlay.store(resolve, std::memory_order_relaxed);
}

/// Turn on the path log. Separate from the root so tracing works even when the
/// redirect is disabled.
extern "C" void cordial_set_path_trace(int on) {
    g_trace = on != 0;
}

extern "C" const CordialSystemSymbol* cordial_system_symbols(size_t* count) {
    static const CordialSystemSymbol table[] = {
        {"stat", (void*)&s_stat},
        {"lstat", (void*)&s_lstat},
        {"access", (void*)&s_access},
        {"opendir", (void*)&s_opendir},
        {"realpath", (void*)&s_realpath},
        {"readlink", (void*)&s_readlink},
        {"fopen", (void*)&s_fopen},
        {"statvfs", (void*)&s_statvfs},
        {"open", (void*)&s_open},
        {"__open_2", (void*)&s_open_2},
    };
    *count = sizeof(table) / sizeof(table[0]);
    return table;
}
