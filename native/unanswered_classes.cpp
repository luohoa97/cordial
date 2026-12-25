// Classes the engine looks up that had no implementation here (the two djinni
// local-storage ones are in `local_storage.cpp`).
//
// **Registering a class matters even when nothing calls it**: libjnivm invents a
// class when `FindClass` misses, and its invented members resolve and return
// null, which can crash far away (docs/analysis/flag-init.md §40).
//
// **Hook a method only where Cordial has a truthful answer.** An unhooked one
// shows up in the end-of-run unresolved report, which beats a plausible zero.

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
/// `getPublicIPv4Addresseses` is the engine's spelling, and correcting it makes
/// the hook silently never fire.
///
/// "Public" means the device's own interface addresses (`getifaddrs`, loopback
/// excluded), as on Android; nothing leaves the machine. **This hands the engine
/// the LAN address**, as the official client does.
class NetworkUtils : public Object {
public:
    static std::shared_ptr<String> getPublicIPv4Addresseses(ENV*, Class*) {
        struct ifaddrs* list = nullptr;
        if (getifaddrs(&list) != 0 || !list) {
            // The signature cannot say "failed", so log it and return empty.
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
        // **Static**, although the dex declares `<init>()V` beside it. An
        // instance hook against a static lookup binds nothing, silently.
        c->Hook(env, "getPublicIPv4Addresseses", &NetworkUtils::getPublicIPv4Addresseses);
    }
};

/// `com.roblox.audio.AppRtcDeviceWrapper`: voice's output routing, the
/// communication mode around a call and the microphone mute.
///
/// `isValid()` answers true because there is a capture and playback path; that
/// false stalled voice is **INFERRED**, so every method logs when called. A
/// desktop has no communication mode, so start and stop change nothing. The mute
/// is implemented (`audio::voice_muted`).
///
/// Prototypes are from the dex. The device is `SPEAKER_PHONE`, the default in
/// the Waydroid trace; that it is ordinal 0 is **INFERRED** from the public
/// AppRTC enum.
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

/// `com.roblox.engine.jni.memstorage.Connection`, what `MemStorage.bind`
/// returns. `<init>(J)V` is deliberately not hooked: discarding the native
/// handle is the §40 failure. In-memory, unrelated to the `rbx-storage` disk
/// cache (docs/analysis/flag-init.md §41).
class MemStorageConnection : public Object {
public:
    static void Register(ENV* env) {
        env->GetClass<MemStorageConnection>("com/roblox/engine/jni/memstorage/Connection");
    }
};

/// `org.webrtc.voiceengine.BuildInfo`, nine static device-identity getters.
/// libjnivm binds by name and static-ness, and a mismatch fails silently.
///
/// Answers come from `device_profile()` in `init_params.cpp`, so BuildInfo
/// agrees with InitParams and the User-Agent. Nothing has been seen calling
/// these yet.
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
/// Registered only, nothing hooked: there is no honest partial audio track, and
/// one that drops buffers would report playing audio nobody can hear. If voice
/// chat reaches it, the unresolved methods say so by name.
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

/// `android.os.Build`, only the fields the engine has been seen reading (#279).
/// From `device_profile()` where it has an answer, else `Cordial`, never a
/// phone's name.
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

/// Registered from `register_platform_classes`.
///
/// **Every class above is its own C++ type, and that is load-bearing.**
/// libjnivm keys one class per type on `typeid`, so two names on one type (a
/// `GetClass<Object>(...)` loop) silently rewrite the earlier one's signatures
/// (docs/analysis/flag-init.md §40).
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
