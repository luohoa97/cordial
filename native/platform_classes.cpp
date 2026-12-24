// `android.app.ActivityThread` and `android.app.Application`.
//
// Native code reaches `ActivityThread.currentActivityThread().getApplication()`
// for a `Context` it was never given, and a joined session showed both calls
// unanswered (docs/analysis/unanswered-jni-observed.tsv). The dex declares only
// those two members.
//
// `PackageManager`, `PackageInfo`, `Signature` and `SigningInfo` are not
// implemented, since nothing has asked. If that changes, read any certificate
// from the supplied APK, never hardcode it
// (docs/analysis/platform-identity.md). Answering truthfully is Cordial's job;
// judging tampering is Roblox's, and integrity flags are out of scope
// (AGENTS.md).

#include <jnivm.h>

#include <memory>
#include <mutex>
#include <string>

namespace cordial {

using jnivm::Class;
using jnivm::ENV;
using jnivm::Object;
using jnivm::String;

// A copy, as elsewhere in this directory; see `to_jni` in `init_params.cpp` for
// what a raw cast would skip.
template <class T>
static auto to_jni(jnivm::ENV* env, const std::shared_ptr<T>& p) {
    return jnivm::JNITypes<std::shared_ptr<T>>::ToJNIType(env, p);
}

namespace {
std::shared_ptr<String> S(const char* v) {
    return std::make_shared<String>(std::string(v ? v : ""));
}
} // namespace

/// `android.app.Application`. `getProcessName()` answers `com.roblox.client`.
///
/// Its own class: libjnivm shares no methods between unrelated `Object`
/// registrations, which is why `register_shared_preferences` in
/// `android_classes.cpp` hooks it too.
class Application : public Object {
public:
    std::shared_ptr<String> getProcessName(ENV*) { return S("com.roblox.client"); }

    static std::shared_ptr<Application> Create(ENV* env) {
        auto p = std::make_shared<Application>();
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<Application>("android/app/Application");
        auto c = env->GetClass("android/app/Application");
        c->HookInstanceFunction(env, "getProcessName", &Application::getProcessName);
    }
};

/// One instance for the process, as Android hands every caller the same object.
static std::shared_ptr<Application> g_application;
static std::mutex g_application_mutex;

static std::shared_ptr<Application> application_singleton(ENV* env) {
    std::lock_guard<std::mutex> lock(g_application_mutex);
    if (!g_application) {
        g_application = Application::Create(env);
    }
    return g_application;
}

/// `android.app.ActivityThread`, which exists only to be asked for the
/// `Application` above.
class ActivityThread : public Object {
public:
    std::shared_ptr<Application> getApplication(ENV* env) { return application_singleton(env); }

    static std::shared_ptr<ActivityThread> currentActivityThread(ENV* env, Class*) {
        auto p = std::make_shared<ActivityThread>();
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<ActivityThread>("android/app/ActivityThread");
        auto c = env->GetClass("android/app/ActivityThread");
        c->HookInstanceFunction(env, "getApplication", &ActivityThread::getApplication);
        c->Hook(env, "currentActivityThread", &ActivityThread::currentActivityThread);
    }
};

// Defined in `unanswered_classes.cpp`.
void register_unanswered_classes(ENV* env);

void register_platform_classes(ENV* env) {
    Application::Register(env);
    ActivityThread::Register(env);
    // Piggy-backed on this call site rather than given its own in
    // `android_classes.cpp`, because that file was being edited by other work
    // in flight and parallel agents have collided in `native/` more than once.
    register_unanswered_classes(env);
}

} // namespace cordial
