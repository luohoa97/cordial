// The engine's natives that take flags, client settings and refresh rates, and
// the two that read flags back. `nativePostClientSettingsLoadedInitialization3`,
// which ends that handshake, is in init_params.cpp with the `ArrayList` it takes.

#include <jnivm.h>
#include "local_frame.h"
#include "to_jni.h"

#include <cstdio>
#include <memory>
#include <string>
#include <vector>

namespace cordial {
/// Defined in `game_activity.cpp`.
jnivm::ENV* process_env();
/// Defined in `init_params.cpp`.
std::shared_ptr<jnivm::String> S_pub(const char* v);
} // namespace cordial

extern "C" {

/// `FlagJniInterface.nativeInitializeNativeFlags(String[])`
///
/// What Android's `bootstrapTheApp()` exists to reach. The engine reports back
/// through `NativeHelper.gameActivity_onFlagsLoaded` or `onFlagsFailed`.
int cordial_init_flags(void* fn, const char* settings_json, char* err, size_t err_len) {
    using Call = jobject (*)(JNIEnv*, jclass, jobjectArray);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativeInitializeNativeFlags is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/client/flags/FlagJniInterface");

        // The array is a list of flag *names to cache*, not a settings document:
        // given ClientSettings JSON, the engine takes the whole document as one
        // name. Values come from the engine's own load. The real client passes
        // the names in `docs/traces/native-flag-names.txt`.
        //
        // `settings_json` is a newline-separated list; blank lines are skipped.
        std::vector<std::string> names;
        if (settings_json) {
            std::string all(settings_json);
            size_t pos = 0;
            while (pos <= all.size()) {
                size_t nl = all.find('\n', pos);
                if (nl == std::string::npos) nl = all.size();
                std::string one = all.substr(pos, nl - pos);
                while (!one.empty() && (one.back() == '\r' || one.back() == ' ')) one.pop_back();
                if (!one.empty()) names.push_back(one);
                if (nl == all.size()) break;
                pos = nl + 1;
            }
        }
        auto arr = std::make_shared<jnivm::Array<jnivm::String>>(names.size());
        for (size_t k = 0; k < names.size(); ++k) {
            (*arr)[k] = std::make_shared<jnivm::String>(names[k]);
        }
        reinterpret_cast<Call>(fn)(
            env->GetJNIEnv(),
            (jclass)cordial::to_jni(env, cls),
            (jobjectArray)cordial::to_jni(env, arr));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// `NativeGLInterface.nativePassCurrentDisplayRefreshRate(F)V` and
/// `nativePassSupportedRefreshRates([F)V`. Whether telling the engine changes
/// anything is untested. Which rate to report across two outputs is decided in
/// `crates/cordial-runtime/src/refresh.rs`.
int cordial_pass_current_refresh_rate(void* fn, float hz, char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jclass, jfloat);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativePassCurrentDisplayRefreshRate is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(), (jclass)cordial::to_jni(env, cls),
                                   static_cast<jfloat>(hz));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

int cordial_pass_supported_refresh_rates(void* fn, const float* rates, size_t count, char* err,
                                         size_t err_len) {
    using Call = void (*)(JNIEnv*, jclass, jfloatArray);
    auto* env = cordial::process_env();
    if (!fn || !env || (!rates && count)) {
        snprintf(err, err_len, "no JavaVM, or nativePassSupportedRefreshRates is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        auto arr = std::make_shared<jnivm::Array<jfloat>>(count);
        for (size_t i = 0; i < count; ++i) {
            (*arr)[i] = static_cast<jfloat>(rates[i]);
        }
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(), (jclass)cordial::to_jni(env, cls),
                                   (jfloatArray)cordial::to_jni(env, arr));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// `NativeGLInterface.readLocalFlags()`: the engine returns its bundled or
/// cached flag defaults as a `ClientLocalFlags`. It takes no arguments, so
/// calling it directly forges nothing.
int cordial_read_local_flags(void* fn, char* err, size_t err_len) {
    using Call = jobject (*)(JNIEnv*, jclass);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or readLocalFlags is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(), (jclass)cordial::to_jni(env, cls));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// `NativeGLInterface.nativeInitClientSettings(String, String, String)I`
///
/// On Android the app fetches `clientsettings.roblox.com` and hands the response
/// to the engine through this, so passing Roblox's real response is the
/// legitimate interface. The roles of the three strings are not established;
/// they are passed through as given.
int cordial_init_client_settings(void* fn, const char* a, const char* b, const char* c,
                                 jint* out_result, char* err, size_t err_len) {
    using Call = jint (*)(JNIEnv*, jclass, jstring, jstring, jstring);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativeInitClientSettings is not exported");
        return -1;
    }
    try {
        // flag_reapply.rs sends the 1.6 MB document twice after each engine refresh.
        cordial::LocalFrame frame(env->GetJNIEnv(), 4);
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        auto sa = cordial::S_pub(a ? a : "");
        auto sb = cordial::S_pub(b ? b : "");
        auto sc = cordial::S_pub(c ? c : "");
        jint result = reinterpret_cast<Call>(fn)(
            env->GetJNIEnv(),
            (jclass)cordial::to_jni(env, cls),
            (jstring)cordial::to_jni(env, sa),
            (jstring)cordial::to_jni(env, sb),
            (jstring)cordial::to_jni(env, sc));
        if (out_result) {
            *out_result = result;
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

/// `FlagJniInterface.nativeGetFInt(String, int)I`: read a live `FInt` back out
/// of the engine, read-only, so an override need not be inferred from behaviour
/// (docs/analysis/flag-init.md §22). The second argument is returned when the
/// flag is not registered, so a sentinel tells "set to zero" from "not a flag".
int cordial_get_fint(void* fn, const char* name, jint fallback, jint* out_result,
                     char* err, size_t err_len) {
    using Call = jint (*)(JNIEnv*, jclass, jstring, jint);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativeGetFInt is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/client/flags/FlagJniInterface");
        auto sname = cordial::S_pub(name ? name : "");
        jint result = reinterpret_cast<Call>(fn)(
            env->GetJNIEnv(),
            (jclass)cordial::to_jni(env, cls),
            (jstring)cordial::to_jni(env, sname),
            fallback);
        if (out_result) {
            *out_result = result;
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

/// `NativeGLInterface.nativeInitClientSettingsCachedCompressed([B, String,
/// String, String, long, boolean)I`
///
/// Hands the engine back its own compressed flag cache (`flag_cache.dat`).
/// **Not established** that this sets its flags-loaded state
/// (docs/analysis/flag-init.md §22). Arguments are passed through as given.
int cordial_init_client_settings_cached_compressed(void* fn, const void* data, size_t len,
                                                   const char* a, const char* b, const char* c,
                                                   long long when, int flag, jint* out_result,
                                                   char* err, size_t err_len) {
    using Call = jint (*)(JNIEnv*, jclass, jbyteArray, jstring, jstring, jstring, jlong, jboolean);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativeInitClientSettingsCachedCompressed is not exported");
        return -1;
    }
    if (len > INT32_MAX) {
        snprintf(err, err_len, "the cached settings are longer than a Java array can be");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        auto bytes = std::make_shared<jnivm::Array<jbyte>>(static_cast<jsize>(len));
        if (len != 0 && data != nullptr) {
            memcpy(bytes->getArray(), data, len);
        }
        auto sa = cordial::S_pub(a ? a : "");
        auto sb = cordial::S_pub(b ? b : "");
        auto sc = cordial::S_pub(c ? c : "");
        jint result = reinterpret_cast<Call>(fn)(
            env->GetJNIEnv(),
            (jclass)cordial::to_jni(env, cls),
            (jbyteArray)cordial::to_jni(env, bytes),
            (jstring)cordial::to_jni(env, sa),
            (jstring)cordial::to_jni(env, sb),
            (jstring)cordial::to_jni(env, sc),
            static_cast<jlong>(when),
            static_cast<jboolean>(flag ? JNI_TRUE : JNI_FALSE));
        if (out_result) {
            *out_result = result;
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

/// `MainGameActivity.nativePreloadFlagOverrides(String)V`
///
/// The JSON is passed through unexamined, so the caller can try candidate shapes
/// (a flat map, or `{"applicationSettings":{...}}` as `ClientSettings` returns)
/// and compare the flags verdict.
int cordial_preload_flag_overrides(void* fn, const char* json, char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject, jstring);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativePreloadFlagOverrides is not exported");
        return -1;
    }
    try {
        // An instance native (per `cordial_set_init_params`'s precedent just
        // above): the second argument is an Activity instance, not the class.
        auto activity = std::make_shared<jnivm::Object>();
        auto s = cordial::S_pub(json ? json : "");
        reinterpret_cast<Call>(fn)(
            env->GetJNIEnv(),
            (jobject)cordial::to_jni(env, activity),
            (jstring)cordial::to_jni(env, s));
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
