// The engine's cookie jar, and the persisting Cordial has to do for it.
//
// **The engine never writes its cookies to disk.** It holds them in memory and
// expects the app's Java side to persist them, so without this a sign-in is lost
// on restart. No shutdown path can flush a file that is never written.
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
// verbosity. `onSetCookie`'s first argument goes straight back to the engine's
// jar. Only the *host* of the URL leaves this file, extracted first, because the
// query can carry a one-time ticket.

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

/// Where an observed host is handed to the Rust store. Null until
/// `cordial_cookies_set_host_sink` installs one, which is the state a run with
/// cookie persistence switched off stays in — the class is still registered so
/// the engine's callback resolves, but nothing is recorded.
void (*g_host_sink)(const char*) = nullptr;

/// The handler object the engine holds. Kept alive here for the life of the
/// process on purpose: the engine stores the reference and calls back into it
/// from its own HTTP thread whenever a response carries `Set-Cookie`, which is
/// long after the registering call has returned and every local frame that
/// might otherwise have owned it has gone.
std::shared_ptr<Object> g_handler;

/// The host out of a URL, and nothing else.
///
/// Deliberately not a URL parser. Everything after the authority is dropped
/// without being examined, because a Roblox URL's query string can carry a
/// one-time authentication ticket and this value's whole purpose is to be
/// recorded somewhere Cordial can see it later.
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
/// The interface the engine calls back through. The `$` is not decoration —
/// the dex declares this as a nested interface of `JNICookieProtocol`, and
/// libjnivm matches on the exact binary name, so registering the top-level
/// spelling would leave the engine holding an object whose method never
/// resolves. That failure is silent and looks precisely like cookies simply
/// not arriving.
class OnSetCookieHandler : public Object {
public:
    /// `onSetCookie([Ljava/lang/String;Ljava/lang/String;)V`
    ///
    /// The cookies argument is the live session and is deliberately never
    /// read. The engine already holds these in its own jar — this callback is
    /// a notification that the jar changed, not the only copy of it — so the
    /// useful thing to take is which host changed, and to read the jar back
    /// properly through `nativeGetCookiesForDomain` at a moment of our own
    /// choosing rather than reassembling it from `Set-Cookie` headers here.
    ///
    /// Reading it back rather than parsing it here also avoids calling into
    /// the engine from inside the engine's own callback, on its own HTTP
    /// thread.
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
///
/// Separate from registration so that the control run — same binary, cookie
/// persistence switched off — differs in exactly one thing: whether anything
/// is listening. The class stays registered either way, so a difference in
/// behaviour cannot be confused with the engine failing to resolve the
/// callback.
void cordial_cookies_set_host_sink(void (*sink)(const char*)) {
    cordial::g_host_sink = sink;
}

/// `JNICookieProtocol.updateOnSetCookieHandler(OnSetCookieHandler)`.
///
/// Hands the engine an object to call when its jar changes. Verified firing
/// four times in the Waydroid capture, on a *logged-out* cold start — the
/// device and tracking cookies exercise the identical plumbing an auth cookie
/// does, which is what makes this testable without an account.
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

/// A static native taking one `String` and returning one —
/// `nativeGetCookiesForDomain` and `nativeGetCookiesInNetscapeFormat`.
///
/// Writes into a caller-supplied buffer and reports the length it wanted in
/// `needed`. **Truncation is an error, not a short answer.** A cookie jar cut
/// off mid-value would still parse as a list of cookies, and handing that back
/// to the engine on the next launch is the "half-token that parses" failure —
/// it presents as an invalid session rather than as a Cordial bug, which is
/// the worst place for it to present.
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
