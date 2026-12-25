// `com.roblox.engine.jni.NativeQuoteInterface`: the keystore attestation quote
// the client asks Java for after joining an experience.
//
// The idea, and the shape of the answer, are adapted from Nightcap
// (https://github.com/CoderDayton/nightcap, commit 1632681), a fork of Mocktail,
// both Apache-2.0. Nightcap found that unanswered, libjnivm returned null, the
// server got no reply and some experiences dropped the session with error 319.
// The implementation is written for Cordial's hook API and is not a copy. See
// NOTICE.
//
// INFERRED, from Nightcap's source and not observed in a Cordial run: the class
// name, the `([B)[B` descriptor, and that null produces 319 here.
//
// **What is answered, and what is deliberately not.** A desktop has no Android
// Keystore, so the reply is "no attestation available" with the error text such
// a device gives: [1, 0, text] (status 1, available 0), where one with a
// keystore answers [1, 1, chain]. Cordial never builds a certificate chain or
// token: that would claim hardware that does not exist, a stub that lies, and is
// the line between answering an API and defeating a check.

#include "quote_interface.h"

#include <cstring>
#include <memory>

namespace cordial {

using jnivm::Class;
using jnivm::ENV;
using jnivm::Object;

namespace {

constexpr char kUnavailableMessage[] =
    "java.security.KeyStoreException: AndroidKeyStore is not available";
constexpr jbyte kStatusOk = 1;
constexpr jbyte kAttestationUnavailable = 0;
constexpr size_t kHeaderBytes = 2;

class NativeQuoteInterface : public Object {
public:
    /// The request is a challenge for a real keystore to sign. There is none, so
    /// it is not inspected.
    static std::shared_ptr<jnivm::Array<jbyte>> requestResponse(
        ENV*, Class*, std::shared_ptr<jnivm::Array<jbyte>>) {
        const size_t message_len = sizeof(kUnavailableMessage) - 1;
        auto out = std::make_shared<jnivm::Array<jbyte>>(
            static_cast<jsize>(kHeaderBytes + message_len));
        jbyte* bytes = out->getArray();
        bytes[0] = kStatusOk;
        bytes[1] = kAttestationUnavailable;
        memcpy(bytes + kHeaderBytes, kUnavailableMessage, message_len);
        return out;
    }
};

} // namespace

void register_quote_interface(ENV* env) {
    const char* name = "com/roblox/engine/jni/NativeQuoteInterface";
    env->GetClass<NativeQuoteInterface>(name);
    auto c = env->GetClass(name);
    c->Hook(env, "requestResponse", &NativeQuoteInterface::requestResponse);
}

} // namespace cordial
