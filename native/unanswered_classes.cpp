// Classes the engine looks up and Cordial answered with nothing.
//
// A `CORDIAL_JNI_TRACE=ON` capture of a landing-page run shows the engine
// asking libjnivm for 39 distinct classes. Seven of them had no implementation
// anywhere in `native/`. Five are here; the two djinni local-storage ones
// (`ILocalStorageHandlerCore$CppProxy`, `com/snapchat/djinni/NativeObjectManager`)
// belong to the RbxStorage investigation and are deliberately not touched here.
//
// **Why registering a class matters even when nothing calls its methods.**
// libjnivm invents a class when `FindClass` misses, and an invented class
// invents its members too. That is not a harmless placeholder: it is what
// produced the crash in `docs/analysis/flag-init.md` §40, where djinni
// constructed a `java.lang.ref.WeakReference`, libjnivm's fabricated `<init>`
// returned null, and djinni asserted on the null and took the process down
// with `RBXCRASH`. So "the lookup resolves" and "the class behaves" are
// different states, and a resolved lookup against an invented class is the
// more dangerous of the two because it looks fine.
//
// **What is deliberately not hooked, and why that is the honest choice.**
// Only one method across all five is actually invoked on a landing-page run --
// `NetworkUtils.getPublicIPv4Addresseses`, measured, twice. Everything else is
// `FindClass`-only. Hooking a method nothing calls means inventing a return
// value with no observation to check it against, and AGENTS.md's rule is that
// a stub which reports success is worse than one which reports failure,
// because the engine proceeds on an answer that is not true and fails
// somewhere with no relationship to the cause.
//
// (`AppRtcDeviceWrapper` is the exception now: it is fully hooked, because a
// voice place appeared to stall against its old "not valid" answer (INFERRED). Its own comment has
// the reasoning.)
//
// So the rule applied here is: hook a method only where Cordial has a truthful
// answer today. Everything else is left unhooked on purpose. An unhooked
// method on a *registered* class surfaces through libjnivm's own unresolved
// reporting and lands in Cordial's end-of-run table, which is exactly where a
// gap should be visible -- rather than being papered over with a plausible
// zero.

#include <jnivm.h>

#include "pipewire_backend.h"
#include "cordial_log.h"

#include <arpa/inet.h>
#include <ifaddrs.h>
#include <net/if.h>
#include <netinet/in.h>
#include <sys/socket.h>

#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <memory>
#include <string>

namespace cordial {

using jnivm::Class;
using jnivm::ENV;
using jnivm::Object;
using jnivm::String;

/// Device profile from `init_params.cpp` — one source of truth for brand /
/// model / build fields. Declared rather than shared through a header because
/// the framework layer's cross-file surface is declarations like `S_pub`.
struct DeviceProfile {
    const char* brand;
    const char* manufacturer;
    const char* model;
    const char* device;
    const char* product;
    const char* build_id;
    const char* build_type;
    const char* build_release;
    const char* sdk_version;
};
const DeviceProfile& device_profile();

namespace {

std::shared_ptr<String> S(const char* v) {
    return std::make_shared<String>(v ? v : "");
}

/// `com.roblox.engine.jni.util.NetworkUtils`
///
/// The one method in this file that is observed being called: twice on a
/// landing-page run, `Method=getPublicIPv4Addresseses` in the JNI trace. The
/// spelling of the name is the engine's, not a typo introduced here -- the dex
/// declares `getPublicIPv4Addresseses()Ljava/lang/String;` and libjnivm binds
/// by exact name, so correcting it to something that reads better would make
/// the hook silently never fire. That failure mode has cost this project five
/// separate bugs.
///
/// **What "public" means here, and why this returns local interface
/// addresses.** On Android this reads the device's own IPv4 addresses off its
/// network interfaces; it does not call out to a service to discover an
/// internet-facing address, and nothing here does either -- no packet leaves
/// the machine to answer this. `getifaddrs` is the direct equivalent of what
/// the platform does.
///
/// Loopback is excluded because an Android device does not report `127.0.0.1`
/// as one of its addresses and including it would be a different answer from
/// the one the engine expects, not a more complete one.
///
/// **This does hand the engine the machine's LAN address**, which is a real
/// privacy surface and worth stating plainly rather than burying. It is the
/// same value the official Android client reports from the same call, so this
/// is parity rather than new exposure, and answering falsely is not an option
/// this project takes -- but anyone uncomfortable with it should know the call
/// exists rather than discover it later.
class NetworkUtils : public Object {
public:
    static std::shared_ptr<String> getPublicIPv4Addresseses(ENV*, Class*) {
        struct ifaddrs* list = nullptr;
        if (getifaddrs(&list) != 0 || !list) {
            // Reporting an empty string here would say "this device has no
            // addresses", which is a claim about the network rather than
            // about the failure that actually happened. Say so in the log and
            // still return empty, because the signature has nowhere else to
            // put the distinction.
            cordial_logf(CORDIAL_LOG_WARN, "roblox", "NetworkUtils: getifaddrs failed; reporting no addresses");
            if (list) freeifaddrs(list);
            return S("");
        }
        std::string out;
        for (struct ifaddrs* a = list; a; a = a->ifa_next) {
            if (!a->ifa_addr || a->ifa_addr->sa_family != AF_INET) {
                continue;
            }
            if (a->ifa_flags & IFF_LOOPBACK) {
                continue;
            }
            char buf[INET_ADDRSTRLEN] = {};
            auto* in4 = reinterpret_cast<struct sockaddr_in*>(a->ifa_addr);
            if (!inet_ntop(AF_INET, &in4->sin_addr, buf, sizeof(buf))) {
                continue;
            }
            if (!out.empty()) {
                out += ",";
            }
            out += buf;
        }
        freeifaddrs(list);
        return S(out.c_str());
    }

    static void Register(ENV* env) {
        env->GetClass<NetworkUtils>("com/roblox/engine/jni/util/NetworkUtils");
        auto c = env->GetClass("com/roblox/engine/jni/util/NetworkUtils");
        // **Static, and this was got wrong first time round.** The dex
        // declares `<init>()V` beside it, which reads like an instance class,
        // and it was registered with `HookInstanceFunction` on that basis. The
        // engine looks it up the other way, and libjnivm said so plainly on
        // the very first run:
        //
        //   Constructed Unresolved symbol, Class=`...NetworkUtils`,
        //   StaticMethod=`getPublicIPv4Addresseses`, Signature=`()Ljava/lang/String;`
        //
        // An instance hook against a static lookup binds nothing, silently, in
        // both directions -- the sixth instance of that failure in this
        // repository. It is only visible here because the class is registered:
        // an unregistered class would have had libjnivm invent the method and
        // return null with no complaint at all.
        c->Hook(env, "getPublicIPv4Addresseses", &NetworkUtils::getPublicIPv4Addresseses);
    }
};

/// `com.roblox.audio.AppRtcDeviceWrapper`
///
/// Roblox's voice audio-routing wrapper: which output voice plays through, the
/// communication mode around a call, and the call's microphone mute.
///
/// **`isValid()` used to answer false, and that was the wrong honest answer.**
/// It was written when Cordial had no capture path, on the reasoning that a
/// wrapper with nothing behind it should say so. There is a path now -- the
/// engine records voice through `AAudioStream_read` over PipeWire, and plays
/// it through the same output as everything else -- and a mic button that did
/// nothing and logged nothing in a voice place, with the microphone permission
/// granted, is consistent with the engine giving up on a wrapper that says it
/// is unusable. That link is `INFERRED`; nothing on this side has been seen
/// being called yet, which is why every method now says so on stderr.
///
/// What each answer means on a desktop, where routing belongs to the desktop:
/// there is one device, the default one, and no communication mode to enter,
/// so start and stop change nothing and say that. The mute is the one method
/// with a real effect, and it is implemented rather than recorded -- see
/// `audio::voice_muted`.
///
/// Prototypes are the dex's: `<init>(J)V`, `isValid()Z`,
/// `getSelectedAudioDeviceAsInt()I`, `getSelectedAudioDeviceName()String`,
/// `wrapStartCommunication()V`, `wrapStopCommunication()V`,
/// `wrapSetCommunicationMute(Z)V`, all instance methods. The device answer is
/// `SPEAKER_PHONE`, the name Android's own log gives as the default device in
/// `docs/traces/waydroid-roblox-startup.log.gz`; that it is ordinal 0 is
/// recalled from the public AppRTC device enum and is `INFERRED`.
class AppRtcDeviceWrapper : public Object {
public:
    jboolean isValid(ENV*) {
        static std::atomic<bool> said{false};
        if (!said.exchange(true)) {
            cordial_logf(CORDIAL_LOG_DEBUG, "audio",
                "AppRtcDeviceWrapper.isValid: yes. Voice uses the "
                "desktop's default input and output; there is no device to route.");
        }
        return JNI_TRUE;
    }

    jint getSelectedAudioDeviceAsInt(ENV*) {
        cordial_logf(CORDIAL_LOG_DEBUG, "audio", "AppRtcDeviceWrapper.getSelectedAudioDeviceAsInt -> 0 (SPEAKER_PHONE)");
        return 0;
    }

    std::shared_ptr<String> getSelectedAudioDeviceName(ENV*) {
        cordial_logf(CORDIAL_LOG_DEBUG, "audio", "AppRtcDeviceWrapper.getSelectedAudioDeviceName -> SPEAKER_PHONE");
        return std::make_shared<String>("SPEAKER_PHONE");
    }

    void wrapStartCommunication(ENV*) {
        cordial_logf(CORDIAL_LOG_INFO, "audio",
            "AppRtcDeviceWrapper.wrapStartCommunication: a voice call "
            "started. Nothing to switch on a desktop; the microphone opens when Roblox starts "
            "recording.");
    }

    void wrapStopCommunication(ENV*) {
        cordial_logf(CORDIAL_LOG_INFO, "audio", "AppRtcDeviceWrapper.wrapStopCommunication: the voice call ended.");
        audio::voice_muted().store(false);
    }

    void wrapSetCommunicationMute(ENV*, jboolean mute) {
        audio::voice_muted().store(mute != JNI_FALSE);
        cordial_logf(CORDIAL_LOG_DEBUG, "audio", "AppRtcDeviceWrapper.wrapSetCommunicationMute(%s): "
            "microphone samples are %s.", mute ? "true" : "false", mute ? "now silenced" : "passed through");
    }

    static void Register(ENV* env) {
        env->GetClass<AppRtcDeviceWrapper>("com/roblox/audio/AppRtcDeviceWrapper");
        auto c = env->GetClass("com/roblox/audio/AppRtcDeviceWrapper");
        c->HookInstanceFunction(env, "isValid", &AppRtcDeviceWrapper::isValid);
        c->HookInstanceFunction(env, "getSelectedAudioDeviceAsInt", &AppRtcDeviceWrapper::getSelectedAudioDeviceAsInt);
        c->HookInstanceFunction(env, "getSelectedAudioDeviceName", &AppRtcDeviceWrapper::getSelectedAudioDeviceName);
        c->HookInstanceFunction(env, "wrapStartCommunication", &AppRtcDeviceWrapper::wrapStartCommunication);
        c->HookInstanceFunction(env, "wrapStopCommunication", &AppRtcDeviceWrapper::wrapStopCommunication);
        c->HookInstanceFunction(env, "wrapSetCommunicationMute", &AppRtcDeviceWrapper::wrapSetCommunicationMute);
    }
};

/// `com.roblox.engine.jni.memstorage.Connection`
///
/// Registered so the lookup resolves against a real class, and nothing more.
///
/// This is not a subsystem Cordial implements: every method on `MemStorage`
/// (`bind`, `fire`, `getItem`, `setItem`, `hasItem`, `removeItem`) is exported
/// by `libroblox.so` as a `Java_com_roblox_engine_jni_memstorage_*` native, so
/// the engine owns both sides and the app only holds the handle. `Connection`
/// is what `bind` returns, which is why the engine resolves the class -- it
/// needs it to construct the return value -- and `disconnect` and
/// `releaseConnection` are likewise engine natives.
///
/// `<init>(J)V` takes the native handle. It is not hooked: libjnivm's own
/// object construction is what the engine's native side expects to receive,
/// and fabricating a constructor that discards the handle is precisely the
/// §40 failure. Nothing is known to call it here in any case.
///
/// **In-memory, despite the shape of the name.** This is not the `rbx-storage`
/// disk cache and should not be confused with it while that investigation is
/// live -- see `docs/analysis/flag-init.md` §41.
class MemStorageConnection : public Object {
public:
    static void Register(ENV* env) {
        env->GetClass<MemStorageConnection>("com/roblox/engine/jni/memstorage/Connection");
    }
};

/// `org.webrtc.voiceengine.BuildInfo`
///
/// Nine static device-identity getters. Names and static-ness match the dex
/// (`getBrand()Ljava/lang/String;` etc.); libjnivm binds by name and
/// static-vs-instance, and a mismatch fails silently — the same failure that
/// hit `NetworkUtils.getPublicIPv4Addresseses` above.
///
/// Answers come from `device_profile()` in `init_params.cpp` (declared just
/// outside this anonymous namespace), so `CORDIAL_DEVICE_PROFILE=pc-windows-11`
/// changes BuildInfo in the same run as InitParams and the User-Agent. Nothing
/// has been observed calling these yet (the engine resolves the class and
/// stops); they are hooked so a future call cannot invent a second device
/// identity.
class WebRtcBuildInfo : public Object {
public:
#define BUILDINFO_GETTER(name, field)                                          \
    static std::shared_ptr<String> name(ENV*, Class*) {                        \
        return S(device_profile().field);                                      \
    }
    BUILDINFO_GETTER(getBrand, brand)
    BUILDINFO_GETTER(getDeviceManufacturer, manufacturer)
    BUILDINFO_GETTER(getDeviceModel, model)
    BUILDINFO_GETTER(getDevice, device)
    BUILDINFO_GETTER(getDeviceProduct, product)
    BUILDINFO_GETTER(getAndroidBuildId, build_id)
    BUILDINFO_GETTER(getBuildType, build_type)
    BUILDINFO_GETTER(getBuildRelease, build_release)
    BUILDINFO_GETTER(getSdkVersion, sdk_version)
#undef BUILDINFO_GETTER

    static void Register(ENV* env) {
        env->GetClass<WebRtcBuildInfo>("org/webrtc/voiceengine/BuildInfo");
        auto c = env->GetClass("org/webrtc/voiceengine/BuildInfo");
        // Static hooks: the dex declares static methods. Instance hooks would
        // bind nothing and look fine until a CORDIAL_JNI_TRACE run printed
        // `Constructed Unresolved symbol` for each.
        c->Hook(env, "getBrand", &WebRtcBuildInfo::getBrand);
        c->Hook(env, "getDeviceManufacturer", &WebRtcBuildInfo::getDeviceManufacturer);
        c->Hook(env, "getDeviceModel", &WebRtcBuildInfo::getDeviceModel);
        c->Hook(env, "getDevice", &WebRtcBuildInfo::getDevice);
        c->Hook(env, "getDeviceProduct", &WebRtcBuildInfo::getDeviceProduct);
        c->Hook(env, "getAndroidBuildId", &WebRtcBuildInfo::getAndroidBuildId);
        c->Hook(env, "getBuildType", &WebRtcBuildInfo::getBuildType);
        c->Hook(env, "getBuildRelease", &WebRtcBuildInfo::getBuildRelease);
        c->Hook(env, "getSdkVersion", &WebRtcBuildInfo::getSdkVersion);
    }
};

/// `org.webrtc.voiceengine.WebRtcAudioTrack`
///
/// Registered only. This is WebRTC's playback path -- an `AudioTrack`, a
/// dedicated `AudioTrackThread`, an enum of start-error codes and two error
/// callback interfaces. Implementing it would mean standing up a second audio
/// output alongside the FMOD/OpenSL ES path that already works, driven by a
/// thread whose contract nothing here has observed.
///
/// Nothing is hooked. There is no honest partial version of an audio track:
/// one that accepts buffers and drops them would report playing audio that
/// nobody can hear, which is the failure mode `native/opensles.cpp`'s comment
/// exists to warn about. If voice chat ever reaches this class the unresolved
/// methods will say so by name, which is a better starting point for whoever
/// picks it up than a silent sink.
class WebRtcAudioTrack : public Object {
public:
    static void Register(ENV* env) {
        env->GetClass<WebRtcAudioTrack>("org/webrtc/voiceengine/WebRtcAudioTrack");
    }
};

/// `android.os.Debug`. False is true: there is no Java debugger to connect
/// without ART, whatever ptrace is doing.
class AndroidDebug : public Object {
public:
    static jboolean isDebuggerConnected(ENV*, Class*) { return JNI_FALSE; }

    static void Register(ENV* env) {
        env->GetClass<AndroidDebug>("android/os/Debug");
        env->GetClass("android/os/Debug")
            ->Hook(env, "isDebuggerConnected", &AndroidDebug::isDebuggerConnected);
    }
};

/// `android.os.Build`, only the fields the engine has been seen reading
/// (issue #279). Cordial's own name throughout, not a phone's: where
/// `device_profile()` has an answer it is used, so these agree with WebRTC's
/// `BuildInfo`, and the rest say `Cordial`.
class AndroidBuild : public Object {
public:
#define BUILD_FIELD(name, value)                                               \
    static std::shared_ptr<String> name(ENV*, Class*) { return S(value); }
    BUILD_FIELD(BRAND, device_profile().brand)
    BUILD_FIELD(MANUFACTURER, device_profile().manufacturer)
    BUILD_FIELD(MODEL, device_profile().model)
    BUILD_FIELD(DEVICE, device_profile().device)
    BUILD_FIELD(PRODUCT, device_profile().product)
    BUILD_FIELD(BOARD, "Cordial")
    BUILD_FIELD(BOOTLOADER, "Cordial")
    BUILD_FIELD(FINGERPRINT, "Cordial")
    BUILD_FIELD(HARDWARE, "Cordial")
    BUILD_FIELD(TAGS, "Cordial")
    BUILD_FIELD(USER, "Cordial")
#undef BUILD_FIELD

    static void Register(ENV* env) {
        env->GetClass<AndroidBuild>("android/os/Build");
        auto c = env->GetClass("android/os/Build");
#define F(name) c->HookGetterFunction(env, #name, &AndroidBuild::name)
        F(BRAND); F(MANUFACTURER); F(MODEL); F(DEVICE); F(PRODUCT); F(BOARD);
        F(BOOTLOADER); F(FINGERPRINT); F(HARDWARE); F(TAGS); F(USER);
#undef F
    }
};

} // namespace

/// Registered from `register_platform_classes`, which already runs at the
/// right point in `android_classes.cpp`'s bring-up.
///
/// **Every class above is its own C++ type, and that is load-bearing.**
/// libjnivm keys one class per C++ type on `typeid`, so registering two names
/// against the same type -- `GetClass<Object>(...)` in a loop being the way it
/// happens -- leaves the later name owning `typeid` and silently rewrites the
/// signatures of anything registered against the earlier one. That is the bug
/// found in `register_shared_preferences` and recorded in
/// `docs/analysis/flag-init.md` §40; it cost a crash that looked like a djinni
/// fault. Anything added here needs a distinct type for the same reason.
void register_unanswered_classes(ENV* env) {
    NetworkUtils::Register(env);
    AppRtcDeviceWrapper::Register(env);
    MemStorageConnection::Register(env);
    WebRtcBuildInfo::Register(env);
    WebRtcAudioTrack::Register(env);
    AndroidDebug::Register(env);
    AndroidBuild::Register(env);
}

} // namespace cordial
