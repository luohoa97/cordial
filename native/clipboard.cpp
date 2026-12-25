// Copy out of Roblox, and the message-bus subscription it arrives on.
//
// **The engine does not ask for `android.content.ClipboardManager`.**
// `setClipboardText` is a message-bus id
// (`ExternalContentSharing.setClipboardText`), so the engine publishes and
// Cordial has to subscribe, as with `cookies.cpp` and `deeplink.cpp`. Unlike the
// `share*` ids it has no native getter, hence the spelled-out string.
//
// Pasting *into* Roblox involves no JNI: see
// `android::clipboard::paste_into_engine`.
//
// **Nothing in this file prints a clipboard value**, only the message id and
// byte count.
//
// `cordial_messagebus_subscribe` keeps a callback and a `Connection` per message
// id, so one subscriber cannot overwrite another's.

#include <jnivm.h>

#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <atomic>
#include <memory>
#include <mutex>
#include <string>
#include <vector>
#include <unordered_map>

#include "cordial_log.h"
#include "permissions_transport.h"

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

/// One message id's subscription: the callback the engine holds, and the
/// `Connection` `doSubscribeRaw` returned. Both are kept alive because the bus
/// calls back from whichever thread published, long after subscribing.
struct Subscription {
    std::shared_ptr<Object> callback;
    std::shared_ptr<Object> connection;
    std::atomic<long long> connection_ptr{0};
};

/// One entry per message id subscribed. Guarded because subscribing is not
/// obviously single-threaded; delivery (`run`, below) touches neither map nor
/// mutex, since a `Subscription`'s address is stable for the process.
std::mutex g_subscriptions_mutex;
std::unordered_map<std::string, std::unique_ptr<Subscription>> g_subscriptions;

/// The `Subscription` for `message_id`, created on first ask. The reference
/// outlives the lock safely because the value is a `unique_ptr`: a rehash never
/// moves what it points at.
Subscription& subscription_for(const std::string& message_id) {
    std::lock_guard<std::mutex> lock(g_subscriptions_mutex);
    auto& slot = g_subscriptions[message_id];
    if (!slot) {
        slot = std::make_unique<Subscription>();
    }
    return *slot;
}

// `CORDIAL_LOG=clipboard=trace`.
bool trace() {
    return cordial_log_enabled(CORDIAL_LOG_TRACE, "clipboard");
}

} // namespace

/// `com.roblox.universalapp.messagebus.RawCallback`, what the bus calls back
/// through. `(Ljava/lang/String;)V` comes from `MessageBus$a`; a wrong
/// descriptor fails silently, the jnivm log saying `Constructed Unresolved
/// symbol ... Method=\`run\``.
///
/// One instance per subscription, with `sink` and `message_id` set before it
/// reaches `doSubscribeRaw`.
class MessageBusRawCallback : public Object {
public:
    void (*sink)(const char*) = nullptr;
    std::string message_id;

    /// `run(Ljava/lang/String;)V`. The raw JSON is measured and forwarded, never
    /// parsed or printed here; Rust does that, where the rule is tested.
    static void run(ENV*, Object* self, std::shared_ptr<String> payload) {
        auto* cb = dynamic_cast<MessageBusRawCallback*>(self);
        const std::string json =
            payload ? static_cast<const std::string&>(*payload) : std::string();
        if (trace()) {
            cordial_logf(CORDIAL_LOG_TRACE, "clipboard", "messagebus: %s published %zu bytes%s",
                    (cb && !cb->message_id.empty()) ? cb->message_id.c_str() : "(unknown id)",
                    json.size(), (cb && cb->sink) ? "" : " and nothing is listening");
        }
        if (cb && cb->sink) {
            cb->sink(json.c_str());
        }
    }

    static void Register(ENV* env) {
        const char* name = "com/roblox/universalapp/messagebus/RawCallback";
        env->GetClass<MessageBusRawCallback>(name);
        auto c = env->GetClass(name);
        c->HookInstanceFunction(env, "run", &MessageBusRawCallback::run);
    }
};

/// `com.roblox.universalapp.messagebus.Connection`
///
/// The engine builds it with `<init>(J)` and the subscription's address.
/// Without the constructor the `long` is dropped, and it is what
/// `Connection.isConnected(J)` wants to confirm the subscription is live.
class MessageBusConnection : public Object {
public:
    jlong ptr = 0;

    static std::shared_ptr<MessageBusConnection> init(ENV*, Class*, jlong p) {
        auto o = std::make_shared<MessageBusConnection>();
        o->ptr = p;
        return o;
    }

    static void Register(ENV* env) {
        const char* name = "com/roblox/universalapp/messagebus/Connection";
        env->GetClass<MessageBusConnection>(name);
        auto c = env->GetClass(name);
        c->Hook(env, "<init>", &MessageBusConnection::init);
    }
};

/// `com.roblox.universalapp.messagebus.RequestHandlerRaw`, the request half of
/// the bus: the engine waits for the returned string. `Linking.openURL` hands
/// over `{"url": "..."}` and expects `{"success": <bool>}`.
///
/// **The answer has to be honest**, since the engine's Lua shows the user
/// something based on it. The payload is never parsed or printed: a link can
/// carry credentials in its query (docs/analysis/deep-links.md §6.3).
class MessageBusRequestHandlerRaw : public Object {
public:
    /// Fills `out` with the JSON response. Returns non-zero if it wrote one.
    int (*sink)(const char* request, char* out, size_t out_len) = nullptr;
    std::string method_id;

    /// `run(Ljava/lang/String;)Ljava/lang/String;`
    ///
    /// **The descriptor is INFERRED**: the interface has no method in the dex,
    /// but R8's implementor `MessageBus$b.run`, the factory `MessageBus.j` and
    /// mocktail's dispatcher agree. If requests never arrive, suspect this first.
    static std::shared_ptr<String> run(ENV*, Object* self, std::shared_ptr<String> payload) {
        auto* h = dynamic_cast<MessageBusRequestHandlerRaw*>(self);
        const std::string json =
            payload ? static_cast<const std::string&>(*payload) : std::string();
        char out[256] = {0};
        bool answered = false;
        if (h && h->sink) {
            answered = h->sink(json.c_str(), out, sizeof out) != 0;
        }
        if (trace()) {
            cordial_logf(CORDIAL_LOG_TRACE, "clipboard", "messagebus: request %s: %zu bytes in, %s",
                    (h && !h->method_id.empty()) ? h->method_id.c_str() : "(unknown)",
                    json.size(), answered ? "answered" : "no handler");
        }
        return std::make_shared<String>(answered ? std::string(out)
                                                 : std::string("{\"success\":false}"));
    }

    static void Register(ENV* env) {
        const char* name = "com/roblox/universalapp/messagebus/RequestHandlerRaw";
        env->GetClass<MessageBusRequestHandlerRaw>(name);
        auto c = env->GetClass(name);
        c->HookInstanceFunction(env, "run", &MessageBusRequestHandlerRaw::run);
    }
};

/// `com.roblox.universalapp.messagebus.RequestHandlerAsyncRaw`: like
/// `RequestHandlerRaw`, but `run` returns nothing and the answer goes back
/// through `MessageBus.callResponseHandlerRaw(id, response)`.
/// `PermissionsProtocol` needs it to ask for the microphone at all.
///
/// The descriptor is from the dex. One argument is the JSON payload, the other
/// an opaque correlation id; take protocol and method from registration, not
/// from the id.
class MessageBusRequestHandlerAsyncRaw : public Object {
public:
    int (*sink)(const char* request, char* out, size_t out_len) = nullptr;
    permissions::PublishProtocolMethodResponseRaw publish = nullptr;
    permissions::CallResponseHandlerRaw respond = nullptr;
    bool dual_response = false;
    std::string protocol;
    std::string method;

    static bool looks_like_object(const std::string& s) {
        for (char c : s) {
            if (c == ' ' || c == '\t' || c == '\n' || c == '\r') continue;
            return c == '{';
        }
        return false;
    }

    static void run(ENV* env, Object* self, std::shared_ptr<String> a, std::shared_ptr<String> b) {
        auto* h = dynamic_cast<MessageBusRequestHandlerAsyncRaw*>(self);
        const std::string sa = a ? static_cast<const std::string&>(*a) : std::string();
        const std::string sb = b ? static_cast<const std::string&>(*b) : std::string();
        const bool first_is_payload = looks_like_object(sa) || !looks_like_object(sb);
        const std::string& payload = first_is_payload ? sa : sb;
        const std::string& id = first_is_payload ? sb : sa;
        const char* protocol = (h && !h->protocol.empty()) ? h->protocol.c_str() : "(unknown)";
        const char* method = (h && !h->method.empty()) ? h->method.c_str() : "(unknown)";

        char out[1024] = {0};
        const bool answered = h && h->sink && h->sink(payload.c_str(), out, sizeof out) != 0;
        cordial_logf(CORDIAL_LOG_DEBUG, "bridge", "async request %s.%s: %s", protocol, method,
                answered ? "answering" : "no answer");
        if (!answered || !h->respond || !env) {
            return;
        }
        // (id, response), measured: swapped, the run dies at the first answer
        // with `bad_function_call`. Answering from another thread after `run()`
        // returned dies the same way, so it stays inline.
        try {
            auto cls = env->GetClass("com/roblox/universalapp/messagebus/MessageBus");
            auto jprotocol = std::make_shared<String>(h->protocol);
            auto jmethod = std::make_shared<String>(h->method);
            auto jid = std::make_shared<String>(id);
            auto jresp = std::make_shared<String>(std::string(out));
            auto jtelemetry = std::make_shared<String>(std::string("{}"));
            const bool dual = permissions::uses_dual_response(h->dual_response, protocol);
            cordial_logf(CORDIAL_LOG_DEBUG, "bridge", "async response %s.%s: transport=%s", protocol,
                    method, dual ? "protocol+async" : "async");
            permissions::deliver_response({
                env->GetJNIEnv(),
                (jobject)to_jni(env, cls),
                (jstring)to_jni(env, jprotocol),
                (jstring)to_jni(env, jmethod),
                (jstring)to_jni(env, jresp),
                (jstring)to_jni(env, jtelemetry),
                (jstring)to_jni(env, jid),
                h->publish,
                h->respond,
                protocol,
                h->dual_response,
            });
        } catch (const std::exception& e) {
            cordial_logf(CORDIAL_LOG_WARN, "bridge", "async response %s.%s failed: %s", protocol,
                    method, e.what());
        } catch (...) {
            cordial_logf(CORDIAL_LOG_WARN, "bridge", "async response %s.%s failed", protocol, method);
        }
    }

    static void Register(ENV* env) {
        const char* name = "com/roblox/universalapp/messagebus/RequestHandlerAsyncRaw";
        env->GetClass<MessageBusRequestHandlerAsyncRaw>(name);
        auto c = env->GetClass(name);
        c->HookInstanceFunction(env, "run", &MessageBusRequestHandlerAsyncRaw::run);
    }
};

/// Handlers stay alive for the life of the process, so one cannot be collected
/// between registration and the first request.
static std::vector<std::shared_ptr<MessageBusRequestHandlerRaw>>& request_handlers() {
    static std::vector<std::shared_ptr<MessageBusRequestHandlerRaw>> held;
    return held;
}

static std::vector<std::shared_ptr<MessageBusRequestHandlerAsyncRaw>>& async_request_handlers() {
    static std::vector<std::shared_ptr<MessageBusRequestHandlerAsyncRaw>> held;
    return held;
}

/// Registers `RawCallback` and `Connection` once for the process, from
/// `android_classes.cpp`'s `JNI_OnLoad` path. **Do not call it again**: a second
/// `GetClass` under the same name overwrites the first registration.
void register_clipboard_classes(jnivm::ENV* env) {
    MessageBusRawCallback::Register(env);
    MessageBusConnection::Register(env);
    MessageBusRequestHandlerRaw::Register(env);
    MessageBusRequestHandlerAsyncRaw::Register(env);
}

} // namespace cordial

extern "C" {

/// `MessageBus.doSubscribeRaw(String messageId, RawCallback cb, boolean) ->
/// Connection`
///
/// `sink` may be null (the `CORDIAL_SKIP_CLIPBOARD=1` control). It is installed
/// **before** subscribing, because the bus may deliver synchronously from inside
/// `doSubscribeRaw`. The third argument is `false`; that it is a replay option is
/// **INFERRED**. The class is passed as the receiver, as in `deeplink.cpp`.
int cordial_messagebus_subscribe(void* fn, const char* message_id, void (*sink)(const char*),
                                 char* err, size_t err_len) {
    using Call = jobject (*)(JNIEnv*, jobject, jstring, jobject, jboolean);
    auto* env = cordial::process_env();
    if (!fn || !env || !message_id) {
        snprintf(err, err_len, "no JavaVM, or doSubscribeRaw is not exported");
        return -1;
    }
    const std::string id(message_id);
    auto& sub = cordial::subscription_for(id);
    try {
        auto cls = env->GetClass("com/roblox/universalapp/messagebus/MessageBus");
        auto cb = std::make_shared<cordial::MessageBusRawCallback>();
        cb->sink = sink;
        cb->message_id = id;
        auto jid = std::make_shared<cordial::String>(id);
        // Parked before the call, not after: the bus may deliver a message
        // synchronously from inside this very call, and a callback owned only
        // by a local would already be a candidate for collection.
        sub.callback = cb;
        jobject r = reinterpret_cast<Call>(fn)(env->GetJNIEnv(),
                                               (jobject)cordial::to_jni(env, cls),
                                               (jstring)cordial::to_jni(env, jid),
                                               (jobject)cordial::to_jni(env, cb),
                                               (jboolean) false);
        auto* conn = dynamic_cast<cordial::MessageBusConnection*>(
            reinterpret_cast<cordial::Object*>(r));
        if (conn) {
            sub.connection_ptr.store(static_cast<long long>(conn->ptr),
                                     std::memory_order_release);
            // Hold the object as well as its address. The address is what
            // `isConnected` wants; the object is what keeps the engine's own
            // shared_ptr from being released by `Connection.finalize`.
            sub.connection = conn->shared_from_this();
        } else {
            // Not fatal, but not success either: nothing can confirm it.
            sub.connection_ptr.store(0, std::memory_order_release);
            sub.connection.reset();
        }
        return 0;
    } catch (const std::exception& e) {
        sub.callback.reset();
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        sub.callback.reset();
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// Bind a request handler for one protocol method, e.g. `Linking` / `openURL`.
///
/// `fn` is `MessageBus_setRequestHandlerRaw`, with five arguments, not four: the
/// second is the receiver, and the class goes there. It returns nothing, so the
/// only confirmation is a request arriving.
extern "C" int cordial_messagebus_set_request_handler(
    void* fn, const char* protocol, const char* method,
    int (*sink)(const char*, char*, size_t), char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject, jstring, jstring, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env || !protocol || !method) {
        snprintf(err, err_len, "no JavaVM, or setRequestHandlerRaw is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/universalapp/messagebus/MessageBus");
        auto handler = std::make_shared<cordial::MessageBusRequestHandlerRaw>();
        handler->sink = sink;
        handler->method_id = std::string(protocol) + "." + method;
        auto jproto = std::make_shared<cordial::String>(std::string(protocol));
        auto jmethod = std::make_shared<cordial::String>(std::string(method));
        // Held before the call: the bus may deliver a request synchronously
        // from inside it, exactly as the subscribe path may deliver a message.
        cordial::request_handlers().push_back(handler);
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(),
                                   (jobject)cordial::to_jni(env, cls),
                                   (jstring)cordial::to_jni(env, jproto),
                                   (jstring)cordial::to_jni(env, jmethod),
                                   (jobject)cordial::to_jni(env, handler));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// Bind an asynchronous request handler, e.g. `PermissionsProtocol` /
/// `PermissionsRequest`.
///
/// `set_fn` is `setRequestHandlerAsyncRaw`, `publish_fn` is
/// `publishProtocolMethodResponseRaw` and `respond_fn` is
/// `callResponseHandlerRaw`, all taking the class as receiver. The publish
/// prototype is `(JNIEnv*, jobject, protocol, method, response, code,
/// telemetry)`, matching Mocktail's public PermissionsProtocol bridge.
extern "C" int cordial_messagebus_set_request_handler_async(
    void* set_fn, void* publish_fn, void* respond_fn, int dual_response,
    const char* protocol, const char* method,
    int (*sink)(const char*, char*, size_t), char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject, jstring, jstring, jobject);
    auto* env = cordial::process_env();
    if (!set_fn || !respond_fn || !env || !protocol || !method) {
        snprintf(err, err_len, "no JavaVM, or setRequestHandlerAsyncRaw/callResponseHandlerRaw is not exported");
        return -1;
    }
    if (cordial::permissions::uses_dual_response(dual_response != 0, protocol) && !publish_fn) {
        snprintf(err, err_len, "publishProtocolMethodResponseRaw is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/universalapp/messagebus/MessageBus");
        auto handler = std::make_shared<cordial::MessageBusRequestHandlerAsyncRaw>();
        handler->sink = sink;
        handler->publish = reinterpret_cast<cordial::permissions::PublishProtocolMethodResponseRaw>(
            publish_fn);
        handler->respond =
            reinterpret_cast<cordial::permissions::CallResponseHandlerRaw>(respond_fn);
        handler->dual_response = dual_response != 0;
        handler->protocol = protocol;
        handler->method = method;
        auto jproto = std::make_shared<cordial::String>(std::string(protocol));
        auto jmethod = std::make_shared<cordial::String>(std::string(method));
        cordial::async_request_handlers().push_back(handler);
        reinterpret_cast<Call>(set_fn)(env->GetJNIEnv(),
                                       (jobject)cordial::to_jni(env, cls),
                                       (jstring)cordial::to_jni(env, jproto),
                                       (jstring)cordial::to_jni(env, jmethod),
                                       (jobject)cordial::to_jni(env, handler));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// The `long` in the `Connection` returned for `message_id`, or 0 if it was
/// never subscribed or no `Connection` came back.
long long cordial_messagebus_connection_ptr(const char* message_id) {
    if (!message_id) {
        return 0;
    }
    std::lock_guard<std::mutex> lock(cordial::g_subscriptions_mutex);
    auto it = cordial::g_subscriptions.find(message_id);
    if (it == cordial::g_subscriptions.end() || !it->second) {
        return 0;
    }
    return it->second->connection_ptr.load(std::memory_order_acquire);
}

/// `Connection.isConnected(J)`, a static native taking the subscription's
/// address. Writes 1 or 0 into `*out_connected`.
int cordial_messagebus_is_connected(void* fn, long long ptr, int* out_connected, char* err,
                                    size_t err_len) {
    using Call = jboolean (*)(JNIEnv*, jobject, jlong);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or isConnected is not exported");
        return -1;
    }
    if (ptr == 0) {
        snprintf(err, err_len, "no Connection came back from doSubscribeRaw");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/universalapp/messagebus/Connection");
        jboolean r = reinterpret_cast<Call>(fn)(env->GetJNIEnv(),
                                                (jobject)cordial::to_jni(env, cls),
                                                static_cast<jlong>(ptr));
        if (out_connected) {
            *out_connected = r ? 1 : 0;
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

} // extern "C"
