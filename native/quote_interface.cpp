// `com.roblox.engine.jni.NativeQuoteInterface`: the keystore attestation quote
// the client asks Java for after joining an experience.
//
// The idea, and the shape of the answer, are adapted from Nightcap
// (https://github.com/CoderDayton/nightcap, commit 1632681), a fork of Mocktail,
// both Apache-2.0. Nightcap found that with nothing answering, libjnivm's
// invented method returned null, the server never received a reply, and some
// experiences dropped the session with error 319. The implementation here is
// written for Cordial's hook API and is not a copy. See NOTICE.
//
// INFERRED, not observed in a Cordial run: that the class name and the
// `([B)[B` descriptor are what this build of the engine asks for, and that a
// null reply is what produces 319 here. Both come from Nightcap's source; no
// Cordial trace or class dump mentions the class yet.
//
// **What is answered, and what is deliberately not.** A desktop has no Android
// Keystore, so the truthful reply is "no attestation available", with the error
// text a device lacking one would give. Cordial never builds a certificate
// chain or a token: that would be an answer claiming hardware that does not
// exist, which is the stub-that-lies AGENTS.md forbids, and it is the line
// between answering an API and defeating a check. The reply is [1, 0, text]:
// status byte 1, attestation-available byte 0, then the message. A device with
// a keystore answers [1, 1, chain] instead.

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
