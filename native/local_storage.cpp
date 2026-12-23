// `com.roblox.protocols.localstorageplatforminterface.generated.*`, and
// `nativeUpdateScreenOrientation`, which shares the file only because both are
// small. `CMakeLists.txt` lists sources by name, so a new `.cpp` must be added
// there.
//
// This is the small per-user key/value store the engine asks the platform to hold
// (`ILocalStorageHandlerCore`, `IPlatformLocalStorageHandler`). It is **not**
// `RbxStorage`, the content cache (docs/analysis/flag-init.md §12).
//
// `setPlatformImpl` takes a Java object implementing
// `IPlatformLocalStorageHandler`, and the engine calls back into it;
// `PlatformLocalStorageHandler` below is that object. The `$CppProxy` natives are
// the reverse direction and are not used here. That the call follows asset manager
// set-up is from mocktail's `ConfigureLocalStorage` (Apache-2.0); nothing is
// transcribed from it.
//
// **This handles secrets.** `getSecureValue`/`setSecureValue` and their
// `ForUser`/`ForCurrentUser` twins carry per-account credentials. Nothing below
// prints a value or a user id at any verbosity; only key names and byte counts.
//
// The store itself is in Rust (`crates/cordial-runtime/src/bin/load/`, keyring
// first, then a fallback), reached through the four `cordial_local_storage_*`
// externs.
//
// **Never make a stub lie.** A value that was never stored, or that the keyring
// would not hand back, is `null`, not `""`, which the engine could not tell from
// an empty value.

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

/// `CORDIAL_LOG=local_storage=trace` -- did the engine ever call this interface?
///
/// `docs/analysis/flag-init.md` §40 established that handing the platform
/// implementation over stops the engine's "Not available on the current
/// platform" warning, and read that as the engine having accepted it. That is
/// evidence about the *registration*, not about any later call: an interface
/// can be accepted and then never used, and nothing in this file could tell
/// the two apart. This is the probe that can. Off by default, because the
/// ordinary client should not print a line every time the engine reads a
/// platform token.
///
/// **Never a value, never a user id**, per this file's header and
/// `secrets.rs`'s. Key names and byte counts only, which is the same line the
/// Rust side draws.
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

// Defined in `android_classes.cpp`, beside `NativeUserJavaInterface` --
// `init_params.cpp` already forward-declares the same four for
// `StartAppParams`, with the comment explaining why this project has one
// source for "who is signed in" rather than a header. Only the two needed
// here are repeated.
jlong identity_user_id();
bool identity_known();

// The Rust side of the secure store. Declared here rather than pulled from a
// generated header for the reason every cross-language boundary in this
// directory is: `cordial-linker-sys`, which owns the usual generated bindings
// for `native/`, was off limits to the task that added this file, so these
// four symbols are declared directly against what
// `crates/cordial-runtime/src/bin/load/` exports with `#[no_mangle]`.
//
// Return codes, shared by all four: `0` succeeded (a "not found" read is a
// success that found nothing, not a failure); anything negative is a reason
// to answer the engine honestly rather than to guess. `cordial_local_storage_get`
// additionally distinguishes "absent" (`1` not set) from "present" (`1` set,
// `*out_len` gives the length written) so the caller never has to infer one
// from the other.
extern "C" {
int cordial_local_storage_get(long long user_id, const char* key, char* out, size_t out_cap,
                               int* found, size_t* out_len);
int cordial_local_storage_set(long long user_id, const char* key, const char* value,
                              size_t value_len);
int cordial_local_storage_delete(long long user_id, const char* key);
int cordial_local_storage_delete_user(long long user_id);
} // extern "C"

// ---------------------------------------------------------------------------
// Which user "current" means.
//
// The interface has three families of method -- plain, `...ForUser(long)` and
// `...ForCurrentUser` -- plus `deleteCurrentUserValues()`, which is not even
// given a user id to work with. All four have to agree on one answer, kept
// here rather than re-derived per call.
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
/// **These are djinni's, not local storage's.** djinni builds a real
/// `WeakReference` object; unimplemented, its `<init>` is a stub returning null
/// and `DJINNI_ASSERT(weakRef)` fails on every later call. A stub
/// `identityHashCode` returning 0 collapses djinni's proxy cache. See
/// docs/analysis/flag-init.md §40.
///
/// The reference is genuinely weak (`std::weak_ptr`): libjnivm has no collector,
/// so a strong one would pin every object djinni wraps.
///
/// If a second djinni surface needs these, move them somewhere neutral.
class WeakReference : public Object {
public:
    std::weak_ptr<Object> referent;

    /// libjnivm rewrites an instance `<init>` lookup into a static one with
    /// the return type folded into the signature -- `NativeFlagsInitResult` in
    /// `init_params.cpp` carries the full explanation, and the trace line
    /// above shows the rewritten signature this has to match exactly.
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

/// `java.lang.System`, only `identityHashCode`.
///
/// Java's contract is "distinct for distinct objects, stable for the life of
/// the object, 0 for null". The object address satisfies all three here
/// because libjnivm objects do not move. Shifted right by four because glibc
/// aligns every allocation to sixteen bytes, so the bottom four bits are
/// always zero and fifteen sixteenths of djinni's buckets would never be used
/// without the shift.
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

/// `java.util.HashSet`, enough of it for `getUsers()`'s return value.
///
/// **What this is not**: a real enumeration of every user this profile has
/// ever stored a value for. Building that would mean listing every item the
/// desktop keyring holds for this profile and reading each one's attributes
/// back, which is a second, heavier D-Bus round trip this call has never been
/// measured to need. What it reports instead is honest on its own narrower
/// terms -- the users Cordial has actually seen this run, seeded from the
/// signed-in identity and grown by `setCurrentUser`/`setSecureValueForUser` --
/// which for the account-per-profile shape this project runs is the same set
/// either way. `size()`/`isEmpty()` only, matching `JavaMap`'s and
/// `JavaList`'s "enough of it" in `init_params.cpp`; no iterator, because
/// nothing here has needed one to observe.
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

/// `com.roblox.protocols.localstorageplatforminterface.generated.IPlatformLocalStorageHandler`
///
/// One instance, constructed once by `cordial_local_storage_set_platform_impl`
/// below and held by the engine for the life of the process -- the same
/// lifetime `cookies.cpp`'s `g_handler` documents for the same reason: the
/// engine calls back into this from its own thread, long after the call that
/// registered it returned, so nothing here may be a local.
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

    /// A single fixed-size buffer rather than the usual libjnivm two-call
    /// growth protocol: these are credentials and small platform tokens, not
    /// documents, and `secrets.rs`'s own bodies (a cookie jar, a whole
    /// identity record) are smaller than this in ordinary operation. A value
    /// that does not fit is refused rather than truncated -- a truncated
    /// credential is a corrupt one, and corrupt is a worse answer than absent.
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
            // Absent, a locked keyring, a value too large for `kMaxValue`, or
            // any other reason the store could not answer -- all of them are
            // "nothing stored" to the engine. `crates/cordial-runtime/src/bin/
            // bin/load/` is where the distinction is logged; nothing here lies
            // about which one happened by returning "" for any of them.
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

/// The descriptors this file actually registered, printed under
/// `CORDIAL_LOG=local_storage=trace`.
///
/// Not decoration. libjnivm derives every hook's signature from the C++ types
/// of the function it is handed, by way of a `typeid`-keyed map that any other
/// registration can move out from under it -- which is exactly the bug §40
/// found, where `jnivm::Object` was left pointing at `android/app/Application`
/// and every `Object`-taking hook here registered under a descriptor the
/// engine would never ask for. **That failure is silent in both directions**:
/// the JNI trace prints the descriptor the *engine* asked for, which is always
/// the right one, and nothing prints what the registered side spelled. This
/// does. Compare it against `tools/dex_method.py --class
/// localstorageplatforminterface`, which is the ground truth.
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

/// `ILocalStorageHandlerCore$CppProxy`, registered only so a null return from
/// `setPlatformImpl` can be read: if the constructor here is reached, the engine
/// built a core and the null was libjnivm's; if not, the engine built none.
///
/// `nativeRef` exists because djinni's `JniInterface` constructor looks the field
/// up on the proxy class.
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

/// `ILocalStorageHandlerCore.setPlatformImpl(IPlatformLocalStorageHandler) ->
/// ILocalStorageHandlerCore`
///
/// A static native (mocktail passes the class as the receiver). The returned core
/// is discarded. It needs the `WeakReference` and `identityHashCode` classes above
/// (docs/analysis/flag-init.md §40).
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
        // The return was discarded until now and the discard hid a fact worth
        // having: djinni's `setPlatformImpl` returns the core it built, so a
        // null here means the engine declined to build one and everything
        // downstream is moot. Reported rather than acted on -- nothing has
        // found a use for the object itself.
        // A Java exception left pending here would be djinni's, thrown out of
        // the call and never looked at by anybody -- which is how §40's
        // `weakRef` failure went unnoticed for as long as it did. Cleared as
        // well as reported: libjnivm keeps it on the ENV, and the next thing
        // to make a JNI call on this thread would otherwise inherit it.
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

/// `NativeInputInterface.nativeUpdateScreenOrientation(I)V`, with the descriptor
/// from the dex (docs/analysis/flag-init.md §16).
///
/// The values are Android's `Configuration.ORIENTATION_*`, the same two
/// `init_params.cpp`'s `Configuration` reports.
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
