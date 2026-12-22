// Copy out of Roblox, and the message-bus subscription it arrives on.
//
// **The engine does not ask for `android.content.ClipboardManager`**: the dex
// references it for Roblox's Java, which Cordial stands in for. `libroblox.so` has
// no clipboard native. `setClipboardText` is a message-bus message id
// (`ExternalContentSharing.setClipboardText`), so the engine publishes and Cordial
// has to be the subscriber, as with `cookies.cpp` and `deeplink.cpp`. The `share*`
// ids have native getters; this one does not, hence the spelled-out string.
//
// Pasting *into* Roblox involves no JNI: Android's `EditText` over the GL surface
// does it (see `CordialTextBoxInfo`), and Cordial's equivalent is
// `android::clipboard::paste_into_engine`.
//
// **Nothing in this file prints a clipboard value.** It is counted and handed on;
// the trace reports the message id and byte count.
//
// The subscribe machinery here is shared by other subscribers:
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

/// One message id's subscription. The callback the engine holds a reference
/// to, and the `Connection` `doSubscribeRaw` handed back, kept alive for the
/// same reason clipboard's original single-slot globals kept theirs — the bus
/// calls back into the callback from whichever thread published, long after
/// the subscribing call returned, and `Connection.isConnected` needs the
/// address inside the `Connection` for as long as anyone might ask about it.
struct Subscription {
    std::shared_ptr<Object> callback;
    std::shared_ptr<Object> connection;
    std::atomic<long long> connection_ptr{0};
};

/// One entry per message id ever passed to `cordial_messagebus_subscribe`.
///
/// A map rather than a single slot: see the file comment for the bug a single
/// slot causes as soon as a second subscriber exists. Guarded by a mutex
/// because subscribing is not obviously single-threaded from this file's own
/// vantage point, even though in practice every subscribe call so far has
/// come from the looper thread. The payload-delivery path (`run`, below)
/// never touches this map or the mutex — a `Subscription` is heap-allocated
/// once and its address is stable for the rest of the process, so a callback
/// that already has its own `Subscription*` needs neither.
std::mutex g_subscriptions_mutex;
std::unordered_map<std::string, std::unique_ptr<Subscription>> g_subscriptions;

/// The `Subscription` for `message_id`, creating an empty one on first ask.
///
/// Returns a reference into heap-allocated storage that outlives the lock,
/// which is safe only because the value is a `unique_ptr`: `unordered_map`
/// insertion can move other *slots* around on rehash, but never the object a
/// `unique_ptr` in some slot points at, so the `Subscription&` returned here
/// stays valid even after a later call inserts a different id and triggers a
/// rehash.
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

/// `com.roblox.universalapp.messagebus.RawCallback`, the interface the bus calls
/// back through. Roblox's Java never calls `run`, so its descriptor
/// `(Ljava/lang/String;)V` comes from `MessageBus$a`, which wraps a JSON
/// `Callback` into one. A wrong descriptor fails silently: the jnivm log says
/// `Constructed Unresolved symbol ... Method=\`run\``.
///
/// There is one instance per subscription: `sink` and `message_id` are set on it
/// before it reaches `doSubscribeRaw`, and `run` reads them off `self`.
class MessageBusRawCallback : public Object {
public:
    void (*sink)(const char*) = nullptr;
    std::string message_id;

    /// `run(Ljava/lang/String;)V`
    ///
    /// The argument is the raw JSON the engine published. It is measured and
    /// forwarded; it is never parsed here and never printed. Parsing belongs
    /// on the Rust side, where `serde_json` already lives and where the rule
    /// about printing names rather than values is written down and tested.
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
/// `doSubscribeRaw` returns one of these, and the engine builds it by calling
/// `<init>(J)` with the address of the subscription it just made. Registered
/// here for two reasons. Without a constructor the engine's `NewObject` gets an
/// unresolved stub and the `long` is dropped on the floor; and with one, that
/// `long` is exactly what `Connection.isConnected(J)` wants, which turns "the
/// subscribe call did not throw" into "the bus says this subscription is live".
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

/// `com.roblox.universalapp.messagebus.RequestHandlerRaw`: the request half of the
/// bus, where the engine waits for the returned string. `Linking.openURL` hands
/// over `{"url": "..."}` and expects `{"success": <bool>}`.
///
/// **The answer has to be honest**: the engine's Lua shows the user something
/// based on that boolean. The payload is forwarded, never parsed or printed,
/// because a link can carry credentials in its query string
/// (docs/analysis/deep-links.md §6.3).
class MessageBusRequestHandlerRaw : public Object {
public:
    /// Fills `out` with the JSON response. Returns non-zero if it wrote one.
    int (*sink)(const char* request, char* out, size_t out_len) = nullptr;
    std::string method_id;

    /// `run(Ljava/lang/String;)Ljava/lang/String;`
    ///
    /// **The descriptor is INFERRED and worth re-checking.** The interface
    /// carries no method in the dex `method_ids` table; three things agree on
    /// the shape -- R8's own implementor `MessageBus$b.run(Ljava/lang/String;)Ljava/lang/String;`,
    /// the factory `MessageBus.j(...)Lcom/roblox/universalapp/messagebus/RequestHandlerRaw;`,
    /// and mocktail's dispatcher, which handles `run` on this class with one
    /// jstring in and a jobject out. A wrong arity here is the failure that
    /// kept NativeTextBoxInfo null for a year, so if requests never arrive,
    /// suspect this line first.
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
/// `RequestHandlerRaw`, but `run` returns nothing and the answer goes back later
/// through `MessageBus.callResponseHandlerRaw(id, response)`.
/// `PermissionsProtocol` needs it to ask for the microphone at all.
///
/// The descriptor is from the dex. The JSON object argument is the payload, the
/// other an opaque correlation id; protocol and method come from registration and
/// must not be rebuilt from the id. The `(id, response)` order was measured:
/// swapped, the run ends at the first answer.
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
        // The order is (id, response), and that is measured, not read off the
        // method's name: on 2026-09-14 the swapped order ended the run at the
        // first answer with `RBXCRASH: UnhandledException (bad_function_call)`,
        // the engine having looked up a handler by the JSON and called the empty
        // one it got back. Answering from another thread after run() returned
        // killed the run the same way, so it stays inline.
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

/// Handlers stay alive for the life of the process.
///
/// The bus holds the engine's own reference, but nothing here would keep the
/// object from being collected between registration and the first request --
/// the same reasoning `subscription_for` records for the subscribe side, and
/// the same fix.
static std::vector<std::shared_ptr<MessageBusRequestHandlerRaw>>& request_handlers() {
    static std::vector<std::shared_ptr<MessageBusRequestHandlerRaw>> held;
    return held;
}

static std::vector<std::shared_ptr<MessageBusRequestHandlerAsyncRaw>>& async_request_handlers() {
    static std::vector<std::shared_ptr<MessageBusRequestHandlerAsyncRaw>> held;
    return held;
}

/// Registers `RawCallback` and `Connection` once for the whole process.
///
/// Called from `android_classes.cpp`'s `JNI_OnLoad` path. Must not be called a
/// second time from anywhere else — a second `GetClass` under the same name
/// overwrites the first registration, which is the exact mistake this file's
/// header describes happening once already. Every subscriber, clipboard
/// included, shares this one registration and gets its own `Subscription`
/// through `cordial_messagebus_subscribe` instead.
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
/// One callback and one `Connection` per `message_id`, kept alive. `sink` may be
/// null (the `CORDIAL_SKIP_CLIPBOARD=1` control). It is installed **before**
/// subscribing, because the bus may deliver synchronously from inside
/// `doSubscribeRaw`.
///
/// The third argument is passed `false`; its meaning is **INFERRED** (a replay
/// option) from position and type. The class is passed as the receiver, as in
/// `deeplink.cpp`.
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
            // Not fatal, and deliberately not reported as success either. A
            // subscribe that returned something other than a Connection has
            // still installed the callback as far as anything here can tell,
            // but nothing can then confirm it, so say so.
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
/// `fn` is `Java_com_roblox_universalapp_messagebus_MessageBus_setRequestHandlerRaw`.
/// Note the arity: five, not four. The second parameter is the receiver, and
/// the class goes there -- the same trick `cordial_messagebus_subscribe` and
/// `deeplink.cpp`'s `publishRaw` caller already rely on against this engine.
///
/// Unlike a subscription this returns nothing, so there is no `Connection` to
/// confirm it with. "Did not throw" is the whole of the available evidence,
/// and the only real confirmation is a request arriving.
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
/// `publishProtocolMethodResponseRaw`, and `respond_fn` is
/// `callResponseHandlerRaw`. All are exported natives on `MessageBus` and take
/// the class as their receiver, like `cordial_messagebus_set_request_handler`.
/// The publish prototype is `(JNIEnv*, jobject, protocol, method, response,
/// code, telemetry)`, matching Mocktail's public PermissionsProtocol bridge.
/// "Did not throw" is again the whole of the evidence until a request arrives.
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

/// The `long` inside the `Connection` a prior `cordial_messagebus_subscribe`
/// for `message_id` returned, or 0 when that id was never subscribed or the
/// engine handed back something this side could not read as a `Connection`.
/// Feeds `cordial_messagebus_is_connected`; on its own it means only that a
/// `Connection` came back at all.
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

/// `Connection.isConnected(J)` — a static native taking the subscription's own
/// address. Writes 1 or 0 into `*out_connected`. Unchanged in shape from
/// clipboard's original version: the address alone is what the native wants,
/// so this does not need to know which message id it came from.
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
