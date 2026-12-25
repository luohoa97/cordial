// The engine's cookie jar, and the persisting Cordial has to do for it.
//
// **The engine never writes its cookies to disk.** It expects the app's Java
// side to persist them, so without this a sign-in is lost on restart.
//
// Three natives, from the dex and confirmed exported:
//
//     JNICookieProtocol.updateOnSetCookieHandler(JNICookieProtocol$OnSetCookieHandler)
//       -> handler.onSetCookie(String[] cookies, String url)
//     NativeSettingsInterface.nativeGetCookiesForDomain(String) -> String
//     NativeSettingsInterface.nativeSetMultipleCookies(String domain, String cookies)
//
// The exported `JNICookieManager_*` family is dead: no dex file names the class.
//
// **Nothing in this file logs, prints or traces a cookie value**, at any
// verbosity. Only the URL's *host* leaves this file, since the query can carry a
// one-time ticket.

#include <jnivm.h>

#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <string>

namespace cordial {

using jnivm::Class;
using jnivm::ENV;
using jnivm::Object;
using jnivm::String;

jnivm::ENV* process_env();

template <class T>
static auto to_jni(jnivm::ENV* env, const std::shared_ptr<T>& p) {
    return jnivm::JNITypes<std::shared_ptr<T>>::ToJNIType(env, p);
}

namespace {

/// Where an observed host is handed to the Rust store. Null when cookie
/// persistence is off; the class is still registered.
void (*g_host_sink)(const char*) = nullptr;

/// The handler object the engine holds, kept alive for the process: it calls
/// back from its HTTP thread long after registering returned.
std::shared_ptr<Object> g_handler;

/// The host out of a URL. Not a parser: the rest is dropped unexamined, since a
/// Roblox query can carry a one-time ticket and this value gets recorded.
std::string host_of(const std::string& url) {
    auto start = url.find("://");
    start = (start == std::string::npos) ? 0 : start + 3;
    auto end = url.find_first_of("/?#", start);
    std::string host = url.substr(start, end == std::string::npos ? end : end - start);
    // Strip credentials and port, both of which would make this a different
    // key for the same jar.
    auto at = host.rfind('@');
    if (at != std::string::npos) {
        host = host.substr(at + 1);
    }
    auto colon = host.rfind(':');
    if (colon != std::string::npos && host.find(']') == std::string::npos) {
        host = host.substr(0, colon);
    }
    return host;
}

} // namespace

/// Mark the jar changed, so the looper's next flush saves it. The host is one
/// the flush asks about anyway; a null sink means persistence is off.
void sync_cookies() {
    if (g_host_sink) {
        g_host_sink("roblox.com");
    }
}

/// `com.roblox.universalapp.cookie.JNICookieProtocol$OnSetCookieHandler`
///
/// libjnivm matches the exact binary name, `$` included; the top-level spelling
/// would fail silently and look like cookies not arriving.
class OnSetCookieHandler : public Object {
public:
    /// `onSetCookie([Ljava/lang/String;Ljava/lang/String;)V`
    ///
    /// The cookies argument is the live session and is never read. Only the host
    /// is taken, and the jar is read back later through
    /// `nativeGetCookiesForDomain`, which also avoids calling into the engine
    /// from inside its own callback on its HTTP thread.
    static void onSetCookie(ENV*, Object*, std::shared_ptr<jnivm::Array<String>>,
                            std::shared_ptr<String> url) {
        if (!g_host_sink || !url) {
            return;
        }
        const std::string host = host_of(static_cast<const std::string&>(*url));
        if (!host.empty()) {
            g_host_sink(host.c_str());
        }
    }

    static void Register(ENV* env) {
        const char* name = "com/roblox/universalapp/cookie/JNICookieProtocol$OnSetCookieHandler";
        env->GetClass<OnSetCookieHandler>(name);
        auto c = env->GetClass(name);
        // `HookInstanceFunction`, as for every instance method in this directory.
        //
        // **INFERRED that this registration is callable**: `--dump-classes` reports it both
        // with and without a receiver, and no logged-out run produces a `Set-Cookie` to settle
        // it. The feature does not depend on it, since the jar is also read back on a timer
        // and at teardown.
        c->HookInstanceFunction(env, "onSetCookie", &OnSetCookieHandler::onSetCookie);
    }
};

void register_cookie_classes(jnivm::ENV* env) {
    OnSetCookieHandler::Register(env);
}

} // namespace cordial

extern "C" {

/// Install the sink observed hosts are reported to, or clear it with null.
/// Separate from registration so the control run differs only in whether
/// anything listens, not in whether the callback resolves.
void cordial_cookies_set_host_sink(void (*sink)(const char*)) {
    cordial::g_host_sink = sink;
}

/// `JNICookieProtocol.updateOnSetCookieHandler(OnSetCookieHandler)`: hands the
/// engine an object to call when its jar changes. It fires logged out too (four
/// times in the Waydroid capture), so it is testable without an account.
int cordial_cookies_register_handler(void* fn, char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or updateOnSetCookieHandler is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/universalapp/cookie/JNICookieProtocol");
        auto handler = std::make_shared<cordial::OnSetCookieHandler>();
        // Park it before the call, not after: the engine may call back
        // synchronously from inside this very call, and a handler owned only
        // by a local would already be a candidate for collection.
        cordial::g_handler = handler;
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(),
                                   (jobject)cordial::to_jni(env, cls),
                                   (jobject)cordial::to_jni(env, handler));
        return 0;
    } catch (const std::exception& e) {
        cordial::g_handler.reset();
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        cordial::g_handler.reset();
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// A static native taking one `String` and returning one
/// (`nativeGetCookiesForDomain`, `nativeGetCookiesInNetscapeFormat`).
///
/// Writes into the caller's buffer and reports the length wanted in `needed`.
/// **Truncation is an error**: a jar cut mid-value still parses, and restored it
/// presents as an invalid session.
int cordial_cookies_get_for_domain(void* fn, const char* class_name, const char* domain,
                                   char* out, size_t out_len, size_t* needed,
                                   char* err, size_t err_len) {
    using Call = jstring (*)(JNIEnv*, jobject, jstring);
    auto* env = cordial::process_env();
    if (!fn || !env || !class_name) {
        snprintf(err, err_len, "no JavaVM, or the cookie native is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass(class_name);
        auto arg = std::make_shared<cordial::String>(std::string(domain ? domain : ""));
        jstring r = reinterpret_cast<Call>(fn)(env->GetJNIEnv(),
                                               (jobject)cordial::to_jni(env, cls),
                                               (jstring)cordial::to_jni(env, arg));
        const auto* s = reinterpret_cast<cordial::String*>(r);
        const std::string value = s ? static_cast<const std::string&>(*s) : std::string();
        if (needed) {
            *needed = value.size();
        }
        if (value.size() >= out_len) {
            // The size is not a secret and naming it is the only way anyone
            // diagnoses this; the value it describes is never printed.
            snprintf(err, err_len, "the jar for this domain is %zu bytes and the buffer is %zu",
                     value.size(), out_len);
            return -1;
        }
        memcpy(out, value.data(), value.size());
        out[value.size()] = '\0';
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
