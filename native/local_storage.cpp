// `com.roblox.protocols.localstorageplatforminterface.generated.*`, and
// `nativeUpdateScreenOrientation`. `CMakeLists.txt` lists sources by name, so a
// new `.cpp` must be added there.
//
// The small per-user key/value store the engine asks the platform to hold. It is
// **not** `RbxStorage`, the content cache (docs/analysis/flag-init.md §12).
//
// `setPlatformImpl` takes a Java object the engine calls back into,
// `PlatformLocalStorageHandler` below. The `$CppProxy` natives are the reverse
// direction and unused. That the call follows asset manager set-up is from
// mocktail's `ConfigureLocalStorage` (Apache-2.0); nothing is transcribed.
//
// **This handles secrets.** The `getSecureValue`/`setSecureValue` families carry
// per-account credentials. Nothing below prints a value or a user id at any
// verbosity, only key names and byte counts.
//
// The store is in Rust (`crates/cordial-runtime/src/bin/load/`, keyring first),
// reached through the four `cordial_local_storage_*` externs.
//
// **Never make a stub lie.** A value never stored, or not handed back by the
// keyring, is `null`, not `""`, which the engine could not tell from empty.

#include <jnivm.h>

#include <cstdio>
#include <cstdlib>
#include <cstdint>
#include <cstring>
#include <memory>
#include <mutex>
#include <set>
#include <string>
#include <vector>
#include "cordial_log.h"

namespace cordial {

using jnivm::Class;
using jnivm::ENV;
using jnivm::Object;
using jnivm::String;

jnivm::ENV* process_env();

// A copy, as elsewhere in this directory; see `to_jni` in `init_params.cpp` for
// what a raw cast would skip.
template <class T>
static auto to_jni(jnivm::ENV* env, const std::shared_ptr<T>& p) {
    return jnivm::JNITypes<std::shared_ptr<T>>::ToJNIType(env, p);
}

/// `CORDIAL_LOG=local_storage=trace`: did the engine ever call this interface?
/// Accepting the registration does not show a later call. Never a value or a
/// user id.
static bool trace_local_storage() {
    return cordial_log_enabled(CORDIAL_LOG_TRACE, "local_storage");
}

static void note_call(const char* method, const char* key) {
    if (!trace_local_storage()) {
        return;
    }
    if (key) {
        cordial_logf(CORDIAL_LOG_TRACE, "local_storage", "%s key=%s", method, key);
    } else {
        cordial_logf(CORDIAL_LOG_TRACE, "local_storage", "%s", method);
    }
}

// Defined in `android_classes.cpp`, the one source of who is signed in.
jlong identity_user_id();
bool identity_known();

// The Rust side of the secure store, exported with `#[no_mangle]` by
// `crates/cordial-runtime/src/bin/load/`.
//
// All four return `0` for success (a read that found nothing included) and a
// negative value for a reason to answer the engine with nothing.
// `cordial_local_storage_get` reports presence in `found`, and the length
// written in `*out_len`.
extern "C" {
int cordial_local_storage_get(long long user_id, const char* key, char* out, size_t out_cap,
                               int* found, size_t* out_len);
int cordial_local_storage_set(long long user_id, const char* key, const char* value,
                              size_t value_len);
int cordial_local_storage_delete(long long user_id, const char* key);
int cordial_local_storage_delete_user(long long user_id);
} // extern "C"

// ---------------------------------------------------------------------------
// Which user "current" means. The plain, `ForUser`, `ForCurrentUser` and
// `deleteCurrentUserValues()` methods all have to agree, so it is kept here.
// ---------------------------------------------------------------------------

namespace {
std::mutex g_users_mutex;
jlong g_current_user = 0;
bool g_current_user_set = false;
std::set<jlong> g_known_users;

/// Seeds from the signed-in identity the first time anything asks, so local
/// storage's notion of "current user" and `NativeUserJavaInterface`'s cannot
/// name two different accounts. Caller holds `g_users_mutex`.
jlong current_user_locked() {
    if (!g_current_user_set) {
        g_current_user = identity_known() ? identity_user_id() : 0;
        g_current_user_set = true;
        if (g_current_user != 0) {
            g_known_users.insert(g_current_user);
        }
    }
    return g_current_user;
}
} // namespace

/// `java.lang.ref.WeakReference` and `java.lang.System.identityHashCode`.
///
/// **These are djinni's.** Unimplemented, `WeakReference.<init>` returns null
/// and `DJINNI_ASSERT(weakRef)` fails on every later call, and a zero
/// `identityHashCode` collapses its proxy cache (docs/analysis/flag-init.md
/// §40). The reference is a `std::weak_ptr`: libjnivm has no collector, so a
/// strong one would pin every wrapped object.
class WeakReference : public Object {
public:
    std::weak_ptr<Object> referent;

    /// libjnivm rewrites an instance `<init>` lookup into a static one returning
    /// the class (see `NativeFlagsInitResult` in `init_params.cpp`).
    static std::shared_ptr<WeakReference> ctor(ENV* env, Class*, std::shared_ptr<Object> o) {
        auto p = std::make_shared<WeakReference>();
        p->referent = o;
        to_jni(env, p);
        return p;
    }

    std::shared_ptr<Object> get(ENV* env) {
        auto o = referent.lock();
        if (o) {
            to_jni(env, o);
        }
        return o;
    }

    static void Register(ENV* env) {
        env->GetClass<WeakReference>("java/lang/ref/WeakReference");
        auto c = env->GetClass("java/lang/ref/WeakReference");
        c->Hook(env, "<init>", &WeakReference::ctor);
        c->HookInstanceFunction(env, "get", &WeakReference::get);
    }
};

/// `java.lang.System`, only `identityHashCode`: the object address, which is
/// stable since libjnivm objects do not move. Shifted right by four, the
/// alignment bits, or most of djinni's buckets would go unused.
class SystemClass : public Object {
public:
    static jint identityHashCode(ENV*, Class*, std::shared_ptr<Object> o) {
        if (!o) {
            return 0;
        }
        auto bits = reinterpret_cast<uintptr_t>(o.get()) >> 4;
        return static_cast<jint>(bits ^ (bits >> 32));
    }

    static void Register(ENV* env) {
        env->GetClass<SystemClass>("java/lang/System");
        auto c = env->GetClass("java/lang/System");
        c->Hook(env, "identityHashCode", &SystemClass::identityHashCode);
    }
};

/// `java.util.HashSet`, enough of it (`size`, `isEmpty`) for `getUsers()`.
///
/// Not an enumeration of every user ever stored, which would cost a second
/// keyring round trip: it is the users Cordial has seen this run, the same set
/// with one account per profile.
class UserSet : public Object {
public:
    std::set<jlong> ids;

    jint size(ENV*) { return static_cast<jint>(ids.size()); }
    jboolean isEmpty(ENV*) { return ids.empty(); }

    static void Register(ENV* env) {
        env->GetClass<UserSet>("java/util/HashSet");
        auto c = env->GetClass("java/util/HashSet");
        c->HookInstanceFunction(env, "size", &UserSet::size);
        c->HookInstanceFunction(env, "isEmpty", &UserSet::isEmpty);
    }
};

/// `...generated.IPlatformLocalStorageHandler`
///
/// One instance, held by the engine for the life of the process and called from
/// its own thread, so nothing here may be a local.
class PlatformLocalStorageHandler : public Object {
public:
    jlong getCurrentUser(ENV*) {
        note_call("getCurrentUser", nullptr);
        std::lock_guard<std::mutex> lock(g_users_mutex);
        return current_user_locked();
    }

    jboolean setCurrentUser(ENV*, jlong userId) {
        note_call("setCurrentUser", nullptr);
        std::lock_guard<std::mutex> lock(g_users_mutex);
        g_current_user = userId;
        g_current_user_set = true;
        g_known_users.insert(userId);
        return JNI_TRUE;
    }

    std::shared_ptr<UserSet> getUsers(ENV* env) {
        note_call("getUsers", nullptr);
        std::lock_guard<std::mutex> lock(g_users_mutex);
        current_user_locked();
        auto set = std::make_shared<UserSet>();
        set->ids = g_known_users;
        to_jni(env, set);
        return set;
    }

    std::shared_ptr<String> getSecureValue(ENV* env, std::shared_ptr<String> key) {
        note_call("getSecureValue", key ? std::string(*key).c_str() : nullptr);
        return read(env, current_user(), key);
    }
    std::shared_ptr<String> getSecureValueForCurrentUser(ENV* env, std::shared_ptr<String> key) {
        note_call("getSecureValueForCurrentUser", key ? std::string(*key).c_str() : nullptr);
        return read(env, current_user(), key);
    }
    std::shared_ptr<String> getSecureValueForUser(ENV* env, std::shared_ptr<String> key,
                                                  jlong userId) {
        note_call("getSecureValueForUser", key ? std::string(*key).c_str() : nullptr);
        return read(env, userId, key);
    }

    jboolean setSecureValue(ENV*, std::shared_ptr<String> key, std::shared_ptr<String> value) {
        note_call("setSecureValue", key ? std::string(*key).c_str() : nullptr);
        return write(current_user(), key, value);
    }
    jboolean setSecureValueForCurrentUser(ENV*, std::shared_ptr<String> key,
                                          std::shared_ptr<String> value) {
        note_call("setSecureValueForCurrentUser", key ? std::string(*key).c_str() : nullptr);
        return write(current_user(), key, value);
    }
    jboolean setSecureValueForUser(ENV*, std::shared_ptr<String> key,
                                   std::shared_ptr<String> value, jlong userId) {
        note_call("setSecureValueForUser", key ? std::string(*key).c_str() : nullptr);
        return write(userId, key, value);
    }

    jboolean deleteSecureValue(ENV*, std::shared_ptr<String> key) {
        note_call("deleteSecureValue", key ? std::string(*key).c_str() : nullptr);
        if (!key) {
            return JNI_FALSE;
        }
        jlong user = current_user();
        std::string k(*key);
        int rc = cordial_local_storage_delete(static_cast<long long>(user), k.c_str());
        return rc == 0 ? JNI_TRUE : JNI_FALSE;
    }

    jboolean deleteUserValues(ENV*, jlong userId) {
        note_call("deleteUserValues", nullptr);
        int rc = cordial_local_storage_delete_user(static_cast<long long>(userId));
        std::lock_guard<std::mutex> lock(g_users_mutex);
        g_known_users.erase(userId);
        return rc == 0 ? JNI_TRUE : JNI_FALSE;
    }

    jboolean deleteCurrentUserValues(ENV* env) {
        note_call("deleteCurrentUserValues", nullptr);
        return deleteUserValues(env, current_user());
    }

    static void Register(ENV* env) {
        const char* name =
            "com/roblox/protocols/localstorageplatforminterface/generated/"
            "IPlatformLocalStorageHandler";
        env->GetClass<PlatformLocalStorageHandler>(name);
        auto c = env->GetClass(name);
        c->HookInstanceFunction(env, "getCurrentUser", &PlatformLocalStorageHandler::getCurrentUser);
        c->HookInstanceFunction(env, "setCurrentUser", &PlatformLocalStorageHandler::setCurrentUser);
        c->HookInstanceFunction(env, "getUsers", &PlatformLocalStorageHandler::getUsers);
        c->HookInstanceFunction(env, "getSecureValue", &PlatformLocalStorageHandler::getSecureValue);
        c->HookInstanceFunction(env, "getSecureValueForCurrentUser",
                                &PlatformLocalStorageHandler::getSecureValueForCurrentUser);
        c->HookInstanceFunction(env, "getSecureValueForUser",
                                &PlatformLocalStorageHandler::getSecureValueForUser);
        c->HookInstanceFunction(env, "setSecureValue", &PlatformLocalStorageHandler::setSecureValue);
        c->HookInstanceFunction(env, "setSecureValueForCurrentUser",
                                &PlatformLocalStorageHandler::setSecureValueForCurrentUser);
        c->HookInstanceFunction(env, "setSecureValueForUser",
                                &PlatformLocalStorageHandler::setSecureValueForUser);
        c->HookInstanceFunction(env, "deleteSecureValue",
                                &PlatformLocalStorageHandler::deleteSecureValue);
        c->HookInstanceFunction(env, "deleteUserValues",
                                &PlatformLocalStorageHandler::deleteUserValues);
        c->HookInstanceFunction(env, "deleteCurrentUserValues",
                                &PlatformLocalStorageHandler::deleteCurrentUserValues);
    }

private:
    static jlong current_user() {
        std::lock_guard<std::mutex> lock(g_users_mutex);
        return current_user_locked();
    }

    /// A fixed buffer: these are credentials and tokens, not documents. A value
    /// that does not fit is refused, since a truncated credential is a corrupt
    /// one.
    static constexpr size_t kMaxValue = 8192;

    static std::shared_ptr<String> read(ENV*, jlong userId, const std::shared_ptr<String>& key) {
        if (!key) {
            return nullptr;
        }
        std::string k(*key);
        // One more than `write` accepts: the Rust side keeps a byte for a NUL,
        // so a value of exactly `kMaxValue` was stored and never read back.
        std::vector<char> buf(kMaxValue + 1);
        int found = 0;
        size_t len = 0;
        int rc = cordial_local_storage_get(static_cast<long long>(userId), k.c_str(), buf.data(),
                                           buf.size(), &found, &len);
        if (rc != 0 || !found) {
            // Absent, a locked keyring or a value over `kMaxValue` are all
            // "nothing stored" to the engine; Rust logs which.
            return nullptr;
        }
        if (len > buf.size()) {
            len = buf.size();
        }
        return std::make_shared<String>(std::string(buf.data(), len));
    }

    static jboolean write(jlong userId, const std::shared_ptr<String>& key,
                          const std::shared_ptr<String>& value) {
        if (!key || !value) {
            return JNI_FALSE;
        }
        std::string k(*key);
        std::string v(*value);
        if (v.size() > kMaxValue) {
            return JNI_FALSE;
        }
        int rc = cordial_local_storage_set(static_cast<long long>(userId), k.c_str(), v.c_str(),
                                           v.size());
        return rc == 0 ? JNI_TRUE : JNI_FALSE;
    }
};

/// The descriptors this file registered, printed under
/// `CORDIAL_LOG=local_storage=trace`.
///
/// libjnivm derives them from the C++ types through a `typeid`-keyed map that
/// another registration can move (flag-init.md §40), and the JNI trace only
/// shows what the *engine* asked for. Compare with `tools/dex_method.py --class
/// localstorageplatforminterface`.
static void dump_registered(ENV* env, const char* name) {
    if (!trace_local_storage()) {
        return;
    }
    auto c = env->GetClass(name);
    if (!c) {
        cordial_logf(CORDIAL_LOG_TRACE, "local_storage", "no class %s", name);
        return;
    }
    for (auto& m : c->methods) {
        cordial_logf(CORDIAL_LOG_TRACE, "local_storage", "registered %s.%s%s%s", name, m->name.data(),
                m->signature.data(), m->_static ? "  (static)" : "");
    }
}

/// `ILocalStorageHandlerCore$CppProxy`, registered so a null from
/// `setPlatformImpl` can be read: if this constructor is reached, the engine
/// built a core. `nativeRef` exists because djinni looks the field up.
class LocalStorageHandlerCoreProxy : public Object {
public:
    jlong nativeRef = 0;

    static std::shared_ptr<LocalStorageHandlerCoreProxy> ctor(ENV* env, Class*, jlong ref) {
        auto p = std::make_shared<LocalStorageHandlerCoreProxy>();
        p->nativeRef = ref;
        to_jni(env, p);
        if (trace_local_storage()) {
            cordial_logf(CORDIAL_LOG_TRACE, "local_storage", "ILocalStorageHandlerCore$CppProxy built");
        }
        return p;
    }

    static void Register(ENV* env) {
        const char* name =
            "com/roblox/protocols/localstorageplatforminterface/generated/"
            "ILocalStorageHandlerCore$CppProxy";
        env->GetClass<LocalStorageHandlerCoreProxy>(name);
        auto c = env->GetClass(name);
        c->Hook(env, "<init>", &LocalStorageHandlerCoreProxy::ctor);
        c->HookInstanceProperty(env, "nativeRef", &LocalStorageHandlerCoreProxy::nativeRef);
    }
};

void register_local_storage_classes(ENV* env) {
    WeakReference::Register(env);
    SystemClass::Register(env);
    UserSet::Register(env);
    PlatformLocalStorageHandler::Register(env);
    LocalStorageHandlerCoreProxy::Register(env);
    dump_registered(env,
                    "com/roblox/protocols/localstorageplatforminterface/generated/"
                    "IPlatformLocalStorageHandler");
    dump_registered(env, "java/lang/ref/WeakReference");
    dump_registered(env, "java/lang/System");
    dump_registered(env, "java/util/HashSet");
}

} // namespace cordial

extern "C" {

/// `ILocalStorageHandlerCore.setPlatformImpl(IPlatformLocalStorageHandler)`, a
/// static native (mocktail passes the class as the receiver). The returned core
/// is discarded. Needs the `WeakReference` and
/// `identityHashCode` classes above (docs/analysis/flag-init.md §40).
int cordial_local_storage_set_platform_impl(void* fn, char* err, size_t err_len) {
    using Call = jobject (*)(JNIEnv*, jclass, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or setPlatformImpl is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass(
            "com/roblox/protocols/localstorageplatforminterface/generated/ILocalStorageHandlerCore");
        auto handler = std::make_shared<cordial::PlatformLocalStorageHandler>();
        cordial::to_jni(env, handler);
        jobject core = reinterpret_cast<Call>(fn)(env->GetJNIEnv(),
                                                  (jclass)cordial::to_jni(env, cls),
                                                  (jobject)cordial::to_jni(env, handler));
        // A null core means the engine declined to build one. A pending Java
        // exception would be djinni's: report it and clear it, or the next JNI
        // call on this thread inherits it.
        auto* jni = env->GetJNIEnv();
        bool pending = jni->ExceptionCheck() == JNI_TRUE;
        if (pending) {
            jni->ExceptionDescribe();
            jni->ExceptionClear();
        }
        if (cordial::trace_local_storage()) {
            cordial_logf(CORDIAL_LOG_TRACE, "local_storage", "setPlatformImpl returned %s%s",
                    core ? "a core" : "null", pending ? ", exception pending" : "");
        }
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// `NativeInputInterface.nativeUpdateScreenOrientation(I)V`, descriptor from the
/// dex (docs/analysis/flag-init.md §16). The values are Android's
/// `Configuration.ORIENTATION_*`, as in `init_params.cpp`.
int cordial_update_screen_orientation(void* fn, int width, int height, char* err, size_t err_len) {
    constexpr jint kOrientationPortrait = 1;
    constexpr jint kOrientationLandscape = 2;
    using Call = void (*)(JNIEnv*, jclass, jint);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativeUpdateScreenOrientation is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeInputInterface");
        jint orientation = width >= height ? kOrientationLandscape : kOrientationPortrait;
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(), (jclass)cordial::to_jni(env, cls), orientation);
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

} // extern "C"
