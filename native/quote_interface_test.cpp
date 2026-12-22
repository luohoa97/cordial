// Drives NativeQuoteInterface.requestResponse through real JNI against libjnivm,
// so the descriptor the hook derives is the one the engine's lookup must match.

#include "quote_interface.h"

#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>

// libjnivm's logger reports unresolved members to the Rust runtime; this binary
// has no runtime, so it keeps the last one here.
static std::string g_unresolved;
static int g_unresolved_count = 0;
extern "C" void cordial_unimplemented_record(unsigned int, const char* detail) {
    g_unresolved = detail;
    ++g_unresolved_count;
}
extern "C" void cordial_log(int, const char*, const char*) {}
extern "C" bool cordial_log_enabled(int, const char*) { return false; }

namespace {

void require(bool ok, const char* what) {
    if (!ok) {
        fprintf(stderr, "quote_interface_test: FAILED: %s\n", what);
        exit(1);
    }
}

} // namespace

int main() {
    jnivm::VM vm;
    auto env = vm.GetEnv();
    cordial::register_quote_interface(env.get());
    JNIEnv* jni = vm.GetJNIEnv();

    jclass cls = jni->FindClass("com/roblox/engine/jni/NativeQuoteInterface");
    require(cls != nullptr, "class resolves");
    jmethodID mid = jni->GetStaticMethodID(cls, "requestResponse", "([B)[B");
    require(mid != nullptr, "requestResponse([B)[B resolves");

    jbyteArray request = jni->NewByteArray(3);
    jbyteArray reply = static_cast<jbyteArray>(jni->CallStaticObjectMethod(cls, mid, request));
    require(reply != nullptr, "reply is not null (null is what produced error 319)");

    const jsize len = jni->GetArrayLength(reply);
    std::string bytes(static_cast<size_t>(len), '\0');
    jni->GetByteArrayRegion(reply, 0, len, reinterpret_cast<jbyte*>(bytes.data()));

    require(len > 2, "reply carries a message");
    require(bytes[0] == 1, "status byte is 1");
    require(bytes[1] == 0, "attestation-available byte is 0, never forged as 1");
    require(bytes.substr(2) == "java.security.KeyStoreException: AndroidKeyStore is not available",
            "message names the missing keystore");

    // A build with libjnivm's trace off has to report a member it does not have
    // (patches/0009), and only once however often it is asked for: without this
    // every user's report said nothing was missing.
    require(g_unresolved_count == 0, "nothing above was unresolved");
    jni->GetStaticMethodID(cls, "noSuchMethod", "()V");
    jni->GetStaticMethodID(cls, "noSuchMethod", "()V");
    require(g_unresolved_count == 1, "a missing method is reported, once");
    require(g_unresolved.find("noSuchMethod") != std::string::npos, "the report names the method");
    jni->GetStaticFieldID(cls, "noSuchField", "I");
    require(g_unresolved_count == 2, "a missing field is reported");
    puts("quote_interface_test: ok");
    return 0;
}
