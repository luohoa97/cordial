// `pthread_create`: an alternate signal stack for every thread the engine
// starts, and a trace of each when asked.
//
// On aarch64 bionic's `pthread_attr_t` is 56 bytes against glibc's 64, so
// `cordial_pthread_attr_real` resolves `attr` to `pthread.rs`'s object first. On
// x86_64 they agree.
//
// Without the signal stack a stack overflow cannot deliver its `SIGSEGV` and the
// process dies printing nothing (ADR-078).
//
// `CORDIAL_LOG=linker::threads=trace` also logs the caller, start function and
// tid from inside the new thread (docs/analysis/flag-init.md §29).

#include <cstdint>
#include <cstdio>
#include <cstring>
#include <pthread.h>
#include <signal.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <unistd.h>

#include "cordial_log.h"

namespace {

bool g_trace = false;

// Cordial's bionic linker loaded libroblox.so, so the host's `dladdr` cannot
// resolve it; `/proc/self/maps` can. Cached on first use.
uintptr_t libroblox_base() {
    static const uintptr_t base = [] {
        FILE* f = std::fopen("/proc/self/maps", "r");
        if (!f) {
            return (uintptr_t)0;
        }
        char line[512];
        uintptr_t found = 0;
        while (std::fgets(line, sizeof line, f)) {
            if (std::strstr(line, "libroblox.so")) {
                unsigned long long start = 0;
                if (std::sscanf(line, "%llx-", &start) == 1) {
                    found = (uintptr_t)start;
                    break;
                }
            }
        }
        std::fclose(f);
        return found;
    }();
    return base;
}

// `libroblox.so+0x…` inside that mapping, else the bare address.
void format_addr(char* buf, size_t n, uintptr_t addr) {
    uintptr_t base = libroblox_base();
    if (base != 0 && addr >= base) {
        std::snprintf(buf, n, "libroblox.so+%#lx", (unsigned long)(addr - base));
    } else {
        std::snprintf(buf, n, "%#lx (outside libroblox.so)", (unsigned long)addr);
    }
}

// Freed when the thread ends, by `pthread_exit` too, which a destructor on the
// trampoline's own frame would miss: the unwinder cannot cross engine frames.
// Rust's threads bring their own, so this is only for the engine's.
struct AlternateStack {
    // The kernel's frame is up to about 11 KiB with AMX. Untouched, this costs
    // address space and no memory.
    static constexpr size_t kSize = 64 * 1024;
    void* memory;

    AlternateStack()
        : memory(::mmap(nullptr, kSize, PROT_READ | PROT_WRITE,
                        MAP_PRIVATE | MAP_ANONYMOUS | MAP_STACK, -1, 0)) {
        if (memory != MAP_FAILED) {
            stack_t stack{};
            stack.ss_sp = memory;
            stack.ss_size = kSize;
            ::sigaltstack(&stack, nullptr);
        }
    }
    ~AlternateStack() {
        if (memory != MAP_FAILED) {
            stack_t off{};
            off.ss_flags = SS_DISABLE;
            ::sigaltstack(&off, nullptr);
            ::munmap(memory, kSize);
        }
    }
};

// Carries the real start routine across the `pthread_create` boundary. Freed
// by the trampoline itself once it has read it, on the new thread, before
// calling into Roblox's own function — nothing else ever touches it.
struct ThreadStart {
    void* (*start_routine)(void*);
    void* arg;
    uintptr_t caller;
};

void* trampoline(void* raw) {
    ThreadStart* ctx = static_cast<ThreadStart*>(raw);
    if (g_trace) {
        // SAFETY: gettid() takes no pointer arguments; this is the new thread's
        // own id, read before it does anything else, which is the point.
        long tid = (long)::syscall(SYS_gettid);

        char caller_s[64];
        char start_s[64];
        format_addr(caller_s, sizeof caller_s, ctx->caller);
        format_addr(start_s, sizeof start_s, (uintptr_t)ctx->start_routine);
        cordial_logf(CORDIAL_LOG_TRACE, "linker::threads", "tid=%ld spawned by caller=%s start_routine=%s",
                     tid, caller_s, start_s);
    }
    thread_local AlternateStack alternate_stack;
    (void)alternate_stack;

    void* (*fn)(void*) = ctx->start_routine;
    void* arg = ctx->arg;
    delete ctx;
    return fn(arg);
}

} // namespace

#if defined(__aarch64__)
// Defined in crates/cordial-runtime/src/bionic/pthread.rs, aarch64 only —
// see that file's own comment on `cordial_pthread_attr_real` for why this
// call exists and what it would silently overrun without it.
extern "C" const void* cordial_pthread_attr_real(const void* attr);
#endif

extern "C" int cordial_pthread_create(pthread_t* thread, const pthread_attr_t* attr,
                                       void* (*start_routine)(void*), void* arg) {
#if defined(__aarch64__)
    attr = reinterpret_cast<const pthread_attr_t*>(cordial_pthread_attr_real(attr));
#endif
    // `__builtin_return_address(0)` is a fixed slot, not a frame-pointer walk, so
    // it is exact with `-fomit-frame-pointer`.
    void* caller = __builtin_return_address(0);
    ThreadStart* ctx = new ThreadStart{start_routine, arg, (uintptr_t)caller};
    int rc = ::pthread_create(thread, attr, trampoline, ctx);
    if (rc != 0) {
        // The thread never started, so nothing will reach the `delete` inside
        // `trampoline`.
        delete ctx;
    }
    return rc;
}

/// Turn on the thread-creation log, `linker::threads` -- see the file comment
/// for why this is a separate target from `linker::paths` rather than folding
/// into it.
extern "C" void cordial_set_thread_trace(int on) {
    g_trace = on != 0;
}

extern "C" struct CordialThreadSymbol {
    const char* name;
    void* addr;
};

extern "C" const CordialThreadSymbol* cordial_thread_symbols(size_t* count) {
    static const CordialThreadSymbol table[] = {
        {"pthread_create", (void*)&cordial_pthread_create},
    };
    *count = sizeof(table) / sizeof(table[0]);
    return table;
}
