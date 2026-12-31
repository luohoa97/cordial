// extern "C" surface over libjnivm, so Rust can stand up a JavaVM.
//
// As with shim.cpp: translation only, no policy.

#include "cordial_log.h"

#include <jnivm.h>

extern "C" void cordial_register_android_classes(void* env);
namespace cordial {
void register_game_activity_classes(jnivm::ENV* env);
void register_init_params_classes(jnivm::ENV* env);
}

/// The process VM, for code that needs the real `jnivm::ENV`. Kept in C++ so
/// Rust never casts a `JNIEnv*` to one, a type confusion that shows up as a null
/// function pointer much later.
namespace cordial { jnivm::ENV* process_env(); }

#include <cstddef>
#include <cstdio>
#include <cstdlib>
#include <exception>
#include <execinfo.h>
#include <unistd.h>
#include <stdexcept>
#include <memory>

namespace {
// The VM owns every class, object and environment it hands out, so it outlives
// anything derived from it. One per process.
std::unique_ptr<jnivm::VM> g_vm;

/// Write the observed Java surface out, if a VM exists and a path was given.
void dump_classes_now() {
#ifdef JNI_DEBUG
    const char* path = getenv("CORDIAL_JNI_DUMP");
    if (path && g_vm) {
        try {
            g_vm->GenerateClassDump(path);
            fprintf(stderr, "    Java surface Roblox reached for -> %s\n", path);
        } catch (...) {
            fprintf(stderr, "    class dump failed\n");
        }
    }
#else
    const char* path = getenv("CORDIAL_JNI_DUMP");
    if (path && *path) {
        fprintf(stderr, "    CORDIAL_JNI_DUMP=%s ignored: built without CORDIAL_JNI_DEBUG=1\n", path);
    }
#endif
}

/// Report an uncaught C++ exception with its stack instead of dying mute. Roblox
/// worker threads call into JNI, libjnivm throws on misuse, and nothing can catch
/// that on a thread Cordial did not start.
[[noreturn]] void report_terminate() {
    fprintf(stderr, "\n*** uncaught C++ exception on thread %ld ***\n", (long)gettid());
    if (auto e = std::current_exception()) {
        try {
            std::rethrow_exception(e);
        } catch (const std::exception& ex) {
            fprintf(stderr, "    what(): %s\n", ex.what());
        } catch (...) {
            fprintf(stderr, "    non-standard exception\n");
        }
    }
    void* frames[32];
    int n = backtrace(frames, 32);
    fprintf(stderr, "    %d frames:\n", n);
    backtrace_symbols_fd(frames, n, 2);

    // Dump before dying. Everything Roblox asked Java for up to this point is
    // the most valuable thing in the process, and it is about to be lost: the
    // failure happens on a thread nobody can catch, so there is no later.
    dump_classes_now();
    _exit(70);
}
} // namespace

namespace {

// A JavaVM whose invocation table logs before delegating, to show which
// invocation call Roblox makes, with which JavaVM.
JNIInvokeInterface g_traced_iface;
JavaVM g_traced_vm;
const JNIInvokeInterface* g_real_iface = nullptr;
JavaVM* g_real_vm = nullptr;
bool g_trace_invoke = false;
thread_local jnivm::VM* g_tls_vm = nullptr;
thread_local jnivm::ENV* g_tls_env = nullptr;

void note(const char* what, JavaVM* vm) {
    if (g_trace_invoke) {
        cordial_logf(CORDIAL_LOG_INFO, "jni", "%s(vm=%p)%s", what, (void*)vm,
                vm == &g_traced_vm ? " [ours]" : " [NOT ours]");
    }
}

jint traced_destroy(JavaVM* vm) {
    note("DestroyJavaVM", vm);
    return g_real_iface->DestroyJavaVM(g_real_vm);
}
jint traced_attach(JavaVM* vm, JNIEnv** env, void* args) {
    note("AttachCurrentThread", vm);
    return g_real_iface->AttachCurrentThread(g_real_vm, env, args);
}
jint traced_attach_daemon(JavaVM* vm, JNIEnv** env, void* args) {
    note("AttachCurrentThreadAsDaemon", vm);
    return g_real_iface->AttachCurrentThreadAsDaemon(g_real_vm, env, args);
}
jint traced_detach(JavaVM* vm) {
    note("DetachCurrentThread", vm);
    g_tls_vm = nullptr;
    g_tls_env = nullptr;
    return g_real_iface->DetachCurrentThread(g_real_vm);
}
jint traced_get_env(JavaVM* vm, void** env, jint version) {
    note("GetEnv", vm);
    return g_real_iface->GetEnv(g_real_vm, env, version);
}

} // namespace

extern "C" {

/// Create the process's JavaVM. Returns the `JavaVM*` Roblox expects in
/// `JNI_OnLoad`, or null if one already exists.
void* cordial_jni_create_vm() {
    if (g_vm) {
        return nullptr;
    }
    std::set_terminate(report_terminate);
    g_vm = std::make_unique<jnivm::VM>();
    // Cordial's Java side, before Roblox can ask for any of it.
    cordial_register_android_classes(g_vm->GetEnv().get());
    cordial::register_game_activity_classes(g_vm->GetEnv().get());
    cordial::register_init_params_classes(g_vm->GetEnv().get());
    g_real_vm = g_vm->GetJavaVM();
    g_real_iface = g_real_vm->functions;

    // Copy the table wholesale (reserved0 has to survive, or libjnivm cannot
    // recover its own VM), then replace only the entry points.
    g_traced_iface = *g_real_iface;
    g_traced_iface.DestroyJavaVM = traced_destroy;
    g_traced_iface.AttachCurrentThread = traced_attach;
    g_traced_iface.AttachCurrentThreadAsDaemon = traced_attach_daemon;
    g_traced_iface.DetachCurrentThread = traced_detach;
    g_traced_iface.GetEnv = traced_get_env;
    g_traced_vm.functions = &g_traced_iface;
    g_trace_invoke = getenv("CORDIAL_JNI_TRACE") != nullptr;

    JavaVM* vm = &g_traced_vm;
    // libjnivm recovers its VM from JavaVM::functions->reserved0. If that is not
    // set, every callback Roblox makes throws before it does anything.
    cordial_logf(CORDIAL_LOG_DEBUG, "jni", "JavaVM=%p functions=%p reserved0=%p (expect %p)",
            (void*)vm, (void*)(vm ? vm->functions : nullptr),
            vm && vm->functions ? vm->functions->reserved0 : nullptr,
            (void*)g_vm.get());
    return vm;
}

/// The current thread's `JNIEnv*`.
void* cordial_jni_env() {
    return g_vm ? g_vm->GetJNIEnv() : nullptr;
}

/// Whether libjnivm was built with `JNI_DEBUG` (`CORDIAL_JNI_DEBUG=1`), which
/// `cordial_jni_dump_classes` needs. Checked at startup so `--dump-classes`
/// fails before running the client rather than at exit.
int cordial_jni_debug_enabled() {
#ifdef JNI_DEBUG
    return 1;
#else
    return 0;
#endif
}

/// Write C++ stubs for every Java class and method the native code has reached
/// for so far. This is the Phase 2 backlog, observed rather than guessed.
int cordial_jni_dump_classes(const char* path) {
#ifdef JNI_DEBUG
    if (!g_vm) {
        return -1;
    }
    g_vm->GenerateClassDump(path);
    return 0;
#else
    (void)path;
    return -2;  // built without JNI_DEBUG
#endif
}

/// The calling thread's JNIEnv, attaching the thread if it has none. The arm64
/// guest's JNI stubs (crates/cordial-runtime/src/guest/jni.rs) use this env in
/// place of the guest's.
void* cordial_jni_thread_env() {
    auto* env = cordial::process_env();
    return env ? env->GetJNIEnv() : nullptr;
}

/// A jmethodID's JNI descriptor. libjnivm's method IDs are its `Method`
/// objects (`(jmethodID)this` throughout method.cpp), and the descriptor is
/// the only thing that says what a variadic Call*Method's arguments are.
const char* cordial_jni_method_signature(void* method) {
    return method ? static_cast<jnivm::Method*>(method)->signature.c_str() : nullptr;
}

/// A jmethodID's name, beside its descriptor, for the guest's call log: the
/// descriptor alone cannot say which Java method a Play press reached.
const char* cordial_jni_method_name(void* method) {
    return method ? static_cast<jnivm::Method*>(method)->name.c_str() : nullptr;
}

/// Call `JNI_OnLoad` with the process JavaVM. libjnivm reports misuse by
/// throwing, and an exception crossing into Rust is a bare core dump, so it is
/// caught here.
///
/// Returns the JNI version, or one of the negative codes below.
int cordial_jni_call_onload(void* fn, char* err, size_t err_len) {
    using OnLoad = jint (*)(JavaVM*, void*);
    if (!fn || !g_vm) {
        return -1;
    }
    try {
        return reinterpret_cast<OnLoad>(fn)(&g_traced_vm, nullptr);
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -2;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -3;
    }
}

} // extern "C"

namespace cordial {
jnivm::ENV* process_env() {
    auto* vm = g_vm.get();
    if (!vm || !g_real_vm) {
        return nullptr;
    }
    if (g_tls_vm == vm && g_tls_env) {
        return g_tls_env;
    }
    // NOT `g_vm->GetEnv()`: it default-constructs a null env for a thread it has
    // not seen, and the engine calls hooks from threads it created.
    // AttachCurrentThread creates one, and is harmless where one exists.
    JNIEnv* env = nullptr;
    if (g_real_vm->AttachCurrentThread(&env, nullptr) != JNI_OK || !env) {
        return nullptr;
    }
    auto* wrapped = jnivm::ENV::FromJNIEnv(env);
    g_tls_vm = vm;
    g_tls_env = wrapped;
    return wrapped;
}
} // namespace cordial

extern "C" {

/// Open a local reference frame on this thread. False, and nothing to pop, while
/// there is no VM. Cordial calls natives directly, so without a frame their
/// local references live as long as the process.
int cordial_jni_push_local_frame() {
    auto* env = cordial::process_env();
    return env && env->GetJNIEnv()->PushLocalFrame(16) == 0;
}

void cordial_jni_pop_local_frame() {
    if (auto* env = cordial::process_env()) env->GetJNIEnv()->PopLocalFrame(nullptr);
}

/// How many local references this thread is holding, for the test.
size_t cordial_jni_local_refs() {
    size_t n = 0;
    if (auto* env = cordial::process_env()) {
        for (const auto& frame : env->localframe) n += frame.size();
    }
    return n;
}

} // extern "C"
