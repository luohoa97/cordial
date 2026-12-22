// Drives NativeQuoteInterface.requestResponse through real JNI against libjnivm,
// so the descriptor the hook derives is the one the engine's lookup must match.

#include "quote_interface.h"

#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>

// libjnivm's logger reports unresolved members to the Rust runtime; this binary
// has no runtime, so a failed lookup here is simply visible as a null id.
extern "C" void cordial_unimplemented_record(unsigned int, const char*) {}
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
    puts("quote_interface_test: ok");
    return 0;
}
