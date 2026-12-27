// A JNIEnv's function table has to stay usable as ART's one static table does:
// the engine saves env->functions, swaps in a thread-local table that calls
// through the saved pointer, and keeps both past the calls that made them.

#include <jnivm.h>

#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <pthread.h>
#include <thread>

// libjnivm's logger reports to the Rust runtime, which this binary lacks.
extern "C" void cordial_unimplemented_record(unsigned int, const char*) {}
extern "C" void cordial_log(int, const char*, const char*) {}
extern "C" bool cordial_log_enabled(int, const char*) { return false; }

namespace {

void require(bool ok, const char* what) {
    if (!ok) {
        fprintf(stderr, "jnivm_env_test: FAILED: %s\n", what);
        exit(1);
    }
}

// What the engine does: GetEnv through the JavaVM, silently attached here.
JNIEnv* get_env(JavaVM* vm) {
    JNIEnv* env = nullptr;
    require(vm->GetEnv(reinterpret_cast<void**>(&env), JNI_VERSION_1_6) == JNI_OK && env, "GetEnv");
    return env;
}

} // namespace

int main() {
    jnivm::VM vm;
    JavaVM* jvm = vm.GetJavaVM();

    // A thread installs its own table and exits without detaching, and a later
    // one gets the same pthread_t.
    JNINativeInterface wrapper;
    pthread_t first;
    std::thread([&] {
        first = pthread_self();
        JNIEnv* env = get_env(jvm);
        wrapper = *env->functions;
        env->functions = &wrapper;
        require(get_env(jvm)->functions == &wrapper, "a thread keeps the table it installed");
    }).join();
    // The dead thread's table was thread-local; its memory is somebody else's now.
    memset(&wrapper, 0, sizeof wrapper);

    // glibc hands a finished thread's stack, and so its pthread_t, to a later one,
    // but does not promise to, so several get the chance.
    bool recycled = false;
    for (int i = 0; i < 100 && !recycled; ++i) {
        std::thread([&] {
            if (!pthread_equal(first, pthread_self())) return;
            recycled = true;
            JNIEnv* env = get_env(jvm);
            require(env->functions != &wrapper, "a new thread does not inherit a dead thread's table");
            require(env->functions->GetVersion(env) == JNI_VERSION_1_6, "its table is callable");
        }).join();
    }
    if (!recycled) puts("jnivm_env_test: no pthread_t was recycled, so that case was not checked");

    // A table pointer saved before DetachCurrentThread outlives it.
    std::thread([&] {
        JNIEnv* env = get_env(jvm);
        const auto* saved = env->functions;
        std::weak_ptr<jnivm::ENV> owner = vm.GetEnv();
        require(env->NewStringUTF("local") != nullptr, "a local reference");
        require(jvm->DetachCurrentThread() == JNI_OK, "detach");
        require(!owner.expired(), "the table saved before DetachCurrentThread is not freed");
        require(owner.lock()->localframe.front().empty(), "detach releases local references");
        require(saved->GetVersion(env) == JNI_VERSION_1_6, "the saved table is callable");
        require(saved->FindClass(env, "java/lang/String") != nullptr, "and still finds its ENV");
    }).join();

    puts("jnivm_env_test: ok");
    return 0;
}
