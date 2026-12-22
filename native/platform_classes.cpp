// `android.app.ActivityThread` and `android.app.Application`.
//
// The engine's native code reaches
// `ActivityThread.currentActivityThread().getApplication()` over JNI (the standard
// way for native code to get a `Context` it was never given), and a real joined
// session showed both calls unanswered
// (`docs/analysis/unanswered-jni-observed.tsv`). The dex declares exactly those
// two members.
//
// `PackageManager`, `PackageInfo`, `Signature` and `SigningInfo` are deliberately
// not implemented: nothing has been observed asking. If that changes, any
// certificate must be read from the supplied APK at call time, never hardcoded
// (docs/analysis/platform-identity.md). Answering a platform call truthfully is
// Cordial's job; judging whether the client is tampered with is Roblox's, and
// integrity flags are out of scope (AGENTS.md).

#include <jnivm.h>

#include <memory>
#include <mutex>
#include <string>

namespace cordial {

using jnivm::Class;
using jnivm::ENV;
using jnivm::Object;
using jnivm::String;

// Every other file in this directory carries its own copy of this rather than
// sharing a header -- see the comment on `to_jni` in `init_params.cpp` for
// what it does that a raw `jnivm::JNITypes<...>::ToJNIType` call would skip
// silently (the class pointer, and keeping the object alive in the local
// frame). Kept identical here on purpose.
template <class T>
static auto to_jni(jnivm::ENV* env, const std::shared_ptr<T>& p) {
    return jnivm::JNITypes<std::shared_ptr<T>>::ToJNIType(env, p);
}

namespace {
std::shared_ptr<String> S(const char* v) {
    return std::make_shared<String>(std::string(v ? v : ""));
}
} // namespace

/// `android.app.Application`. `getProcessName()` answers the package name,
/// `com.roblox.client`, as an unforked single-process app would.
///
/// Registered as its own class, not as `Context`/`Activity`: libjnivm only walks
/// base classes for C++ types with a declared inheritance relationship, so
/// unrelated `Object` registrations share no methods. That is why
/// `register_shared_preferences` in `android_classes.cpp` hooks this class too.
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

/// One instance for the process's lifetime. Real Android hands back the same
/// `Application` object to every caller; nothing here has been observed to
/// depend on that, but there is no reason to hand out a different object each
/// time and a real reason not to (object-identity comparisons, were the engine
/// ever to make one, would otherwise fail for no visible reason).
static std::shared_ptr<Application> g_application;
static std::mutex g_application_mutex;

static std::shared_ptr<Application> application_singleton(ENV* env) {
    std::lock_guard<std::mutex> lock(g_application_mutex);
    if (!g_application) {
        g_application = Application::Create(env);
    }
    return g_application;
}

/// `android.app.ActivityThread`.
///
/// Exists only to be asked for the `Application` above; nothing here has
/// observed the engine construct or hold on to the `ActivityThread` object
/// itself; asked for once and discarded is the pattern the trace shows
/// (`currentActivityThread` immediately followed by `getApplication` on
/// whatever it returned).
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

// Declared here rather than in a header because `native/` has no shared
// header for these registrations and adding one for a single symbol would be
// a bigger change than the thing it carries. See `unanswered_classes.cpp` for
// what it registers and, more importantly, for why most of those classes have
// no methods hooked.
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
