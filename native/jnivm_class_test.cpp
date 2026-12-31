// Concurrent ENV::GetClass readers racing JNIEnv::FindClass inserting new
// classes into vm->classes: the registered class handle must never be missed
// or overwritten (patches/0012).

#include <jnivm.h>

#include <atomic>
#include <chrono>
#include <cstdio>
#include <cstdlib>
#include <string>
#include <thread>
#include <vector>

// libjnivm's logger reports to the Rust runtime, which this binary lacks.
extern "C" void cordial_unimplemented_record(unsigned int, const char*) {}
extern "C" void cordial_log(int, const char*, const char*) {}
extern "C" bool cordial_log_enabled(int, const char*) { return false; }

namespace {

constexpr int kReaders = 3;
constexpr int kInserts = 3000;

void require(bool ok, const char* what) {
    if (!ok) {
        fprintf(stderr, "jnivm_class_test: FAILED: %s\n", what);
        exit(1);
    }
}

} // namespace

int main() {
    const char* known = "com/roblox/engine/jni/NativeInputInterface";
    jnivm::VM vm;
    auto env = vm.GetEnv();
    JNIEnv* jni = vm.GetJNIEnv();
    auto first = env->GetClass(known);
    require(first != nullptr, "initial GetClass returns a class");

    std::atomic<int> ready{0};
    std::atomic<int> wrong{0};
    std::atomic<bool> done{false};
    std::vector<std::thread> readers;
    readers.reserve(kReaders);
    for (int t = 0; t < kReaders; ++t) {
        readers.emplace_back([&] {
            JNIEnv* e = nullptr;
            require(vm.GetJavaVM()->AttachCurrentThread(&e, nullptr) == JNI_OK && e, "attach");
            auto* mine = jnivm::ENV::FromJNIEnv(e);
            ++ready;
            while (!done.load(std::memory_order_acquire)) {
                if (mine->GetClass(known) != first) {
                    wrong.fetch_add(1, std::memory_order_relaxed);
                }
                std::this_thread::sleep_for(std::chrono::microseconds(50));
            }
        });
    }
    while (ready.load(std::memory_order_acquire) < kReaders) {
        std::this_thread::yield();
    }
    for (int i = 0; i < kInserts; ++i) {
        jni->PushLocalFrame(4);
        const std::string name = "com/example/pkg" + std::to_string(i % 40) + "/C" + std::to_string(i);
        jni->FindClass(name.c_str());
        jni->PopLocalFrame(nullptr);
    }
    done.store(true, std::memory_order_release);
    for (auto& r : readers) {
        r.join();
    }
    require(wrong.load() == 0, "reader observed a different class handle during concurrent FindClass");
    require(env->GetClass(known) == first, "registered class was overwritten");

    puts("jnivm_class_test: ok");
    return 0;
}
