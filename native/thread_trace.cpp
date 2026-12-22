// `pthread_create`: an alternate signal stack for every thread the engine
// starts, and a trace of each one when asked for.
//
// docs/analysis/flag-init.md §29 traced `RbxStorage::init`'s failing three
// `stat("")` calls to a freshly spawned thread — a real tid, never seen in the
// log before that line, bottoming out at `start_thread`/`__clone3` rather than
// at `do_dlopen`. Nobody had asked who creates that thread or what it runs
// first, because Cordial did not intercept `pthread_create` at all: it is
// fixed-arity and the bionic/glibc layouts agree on x86_64 (`pthread.rs`'s
// own size table), so forwarding it untouched has always been correct there.
//
// **That stopped being true of `attr` on aarch64, where it is not.**
// bionic's `pthread_attr_t` is 56 bytes there against glibc's 64 — measured
// 2026-09-23, `pthread.rs`'s own doc comment — so an `attr` built by the
// engine's own bionic-compiled code and forwarded straight to the host's
// `pthread_create` would have glibc read 8 bytes past what the engine
// allocated. `cordial_pthread_attr_real` below resolves `attr` to the real,
// correctly-sized object behind `pthread.rs`'s own wrapper before it reaches
// `::pthread_create`; on x86_64 that function does not exist and this file
// changes nothing.
//
// Every thread goes through `trampoline`, which gives it somewhere to run a
// signal handler once its own stack is full. Without that the kernel cannot
// deliver the `SIGSEGV` of a stack overflow and kills the process with nothing
// printed (ADR-078). `attr` and which thread runs what are unchanged.
//
// With the trace on it also records three facts no debugger session in
// this document managed to get all of at once: who called `pthread_create`
// (the return address into libroblox.so, or wherever it was), what function
// the new thread was told to run, and the tid the kernel gives that thread —
// logged from inside the new thread itself, before it runs a single byte of
// what it was actually asked to do, so it is also an answer to "what does it
// do first" in every trace this produces.
//
// Gated behind `CORDIAL_LOG=linker::threads=trace`, matching `linker::paths`
// and `linker::props`: off by default, and one line on stderr per creation
// through the client's log subscriber, not the `printf`-to-stdout libjnivm
// uses — §29's own instrument warning about the two streams buffering
// differently under redirection applies here as much as it did there.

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

// libroblox.so is loaded by Cordial's own bionic linker, not the host
// dynamic loader, so the host's `dladdr` has never heard of it and cannot
// resolve an address inside it. `/proc/self/maps` is the one place that
// mapping is recorded regardless of which loader made it. Found once, on
// first use — magic-statics initialisation is thread-safe without a mutex —
// and cached, because thread creation happens throughout the run and
// re-parsing the map file on every one of them would be a needless cost on
// a call this frequent once the game is up.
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

// `addr` printed as `libroblox.so+0x…` when it falls inside that mapping,
// or as a bare address otherwise — a caller or start routine outside
// libroblox.so is itself a fact worth seeing plainly rather than folding into
// a meaningless offset.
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
    // `__builtin_return_address(0)` reads the address `call` pushed for this
    // frame — a compiler-known fixed slot, not a walk of the frame-pointer
    // chain, so it is exact regardless of `-fomit-frame-pointer` and does not
    // run into the "no frame pointers" caveat that makes anything past the
    // innermost frame guesswork elsewhere in this codebase.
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
