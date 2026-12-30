// Threads looking up methods libjnivm does not have, on one class at once, while
// another calls a method it does have: every name is added once, every thread gets
// the same id for it, and nothing is lost (patches/0011).

#include <jnivm.h>

#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <memory>
#include <string>
#include <thread>
#include <vector>

// libjnivm's logger reports to the Rust runtime, which this binary lacks.
extern "C" void cordial_unimplemented_record(unsigned int, const char*) {}
extern "C" void cordial_log(int, const char*, const char*) {}
extern "C" bool cordial_log_enabled(int, const char*) { return false; }

namespace {

constexpr int kThreads = 8;
constexpr int kNames = 300;

void require(bool ok, const char* what) {
    if (!ok) {
        fprintf(stderr, "jnivm_method_test: FAILED: %s\n", what);
        exit(1);
    }
}

JNIEnv* attach(JavaVM* vm) {
    JNIEnv* env = nullptr;
    require(vm->AttachCurrentThread(&env, nullptr) == JNI_OK && env, "attach");
    return env;
}

struct Ids {
    jmethodID instance[kNames];
    jmethodID statics[kNames];
    jmethodID own[kNames];
};

} // namespace

int main() {
    jnivm::VM vm;
    JavaVM* jvm = vm.GetJavaVM();
    auto env = vm.GetEnv();
    JNIEnv* jni = vm.GetJNIEnv();

    auto klass = env->GetClass("test/Race");
    klass->HookInstanceFunction(env.get(), "hooked", [](jnivm::Object*) -> jint { return 7; });
    jclass cls = jni->FindClass("test/Race");
    jmethodID hooked = jni->GetMethodID(cls, "hooked", "()I");
    auto object = std::make_shared<jnivm::Object>();
    object->clazz = klass;
    jobject obj = jnivm::JNITypes<std::shared_ptr<jnivm::Object>>::ToJNIType(env.get(), object);
    require(jni->CallIntMethod(obj, hooked) == 7, "the hooked method answers");
    const size_t before = klass->methods.size();

    // All threads ask for name `i` together, so that several find it missing.
    std::atomic<int> arrived{0};
    std::atomic<bool> done{false};
    std::vector<std::unique_ptr<Ids>> ids;
    std::vector<std::thread> threads;
    for (int t = 0; t < kThreads; ++t) {
        ids.emplace_back(new Ids());
        Ids* mine = ids.back().get();
        threads.emplace_back([&, t, mine] {
            JNIEnv* e = attach(jvm);
            for (int i = 0; i < kNames; ++i) {
                ++arrived;
                while (arrived.load() < kThreads * (i + 1)) std::this_thread::yield();
                const std::string shared = "shared" + std::to_string(i);
                const std::string own = "own" + std::to_string(t) + "_" + std::to_string(i);
                mine->instance[i] = e->GetMethodID(cls, shared.c_str(), "()V");
                mine->statics[i] = e->GetStaticMethodID(cls, shared.c_str(), "()V");
                mine->own[i] = e->GetMethodID(cls, own.c_str(), "()V");
            }
        });
    }
    // The reader: a call to a hooked method walks the class's methods.
    std::thread caller([&] {
        JNIEnv* e = attach(jvm);
        while (!done.load()) {
            e->PushLocalFrame(4);
            require(e->CallIntMethod(obj, hooked) == 7, "the hooked method answers while others are added");
            e->PopLocalFrame(nullptr);
        }
    });
    for (auto& thread : threads) thread.join();
    done = true;
    caller.join();

    require(klass->methods.size() == before + kNames * (2 + kThreads), "every name added exactly once");
    for (int i = 0; i < kNames; ++i) {
        const std::string shared = "shared" + std::to_string(i);
        const jmethodID instance = jni->GetMethodID(cls, shared.c_str(), "()V");
        const jmethodID statics = jni->GetStaticMethodID(cls, shared.c_str(), "()V");
        require(instance != statics, "static and instance methods are not confused");
        for (int t = 0; t < kThreads; ++t) {
            require(ids[t]->instance[i] == instance, "one id for an instance method");
            require(ids[t]->statics[i] == statics, "one id for a static method");
            const std::string own = "own" + std::to_string(t) + "_" + std::to_string(i);
            require(ids[t]->own[i] == jni->GetMethodID(cls, own.c_str(), "()V"), "no thread's own method is lost");
        }
    }

    puts("jnivm_method_test: ok");
    return 0;
}
