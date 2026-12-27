// Roblox's Android audio surface, answered from PipeWire.
//
// The Java half of audio; `libOpenSLES.so` is `opensles.cpp`, over the same
// backend. Two things here are not OpenSL ES. Device enumeration is Java
// (`AudioManager.getDevices(int)`), so `opensles.cpp` reporting no output
// devices is correct. And the microphone has two doors,
// `org.webrtc.voiceengine.WebRtcAudioRecord` here and the OpenSL ES recorder.
//
// Every method here is declared in the shipping dex (`tools/dex_method.py`);
// anything not declared there is not implemented.
//
// THE MICROPHONE RULE, which the rest of this file is arranged around: no
// PipeWire capture stream may exist while Roblox is not recording. Not paused,
// not muted, not inactive, but absent, because any of those still lights the
// desktop's microphone indicator. `CaptureStream::close()` therefore destroys
// the `pw_stream`.
//
// Four places call `CaptureStream::open()`: `AudioRecord::startRecording` and
// `WebRtcAudioRecord::startRecording` below, `AudioRecorderObject::start_capture`
// in `opensles.cpp` (only from `SL_RECORDSTATE_RECORDING`), and the AAudio input
// stream in `aaudio.cpp`. All close on stop, on pause (OpenSL only) and on
// destroy. Measured in docs/analysis/aaudio-contract.md.
//
// **Enumeration must not open anything**: the Settings microphone picker only
// lists devices and moves a stream that is already open. **Failure closes**:
// every path that cannot honour the rule reports failure instead of opening the
// microphone, including when the engine's callback cannot be reached.

#include <jni.h>
#include <jnivm.h>

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <mutex>
#include <string>
#include <thread>
#include <vector>

#include "aaudio.h"
#include "cordial_log.h"
#include "pipewire_backend.h"

namespace cordial {

// Defined in `jni_shim.cpp`. Declared outside the anonymous namespace below,
// where the declaration would name a different, unit-local symbol and fail to
// link.
jnivm::ENV* process_env();

namespace {

using jnivm::Class;
using jnivm::ENV;
using jnivm::Object;
using String = jnivm::String;

inline std::shared_ptr<String> str(const std::string& v) {
    return std::make_shared<String>(v);
}

/// `getProductName()` is declared `()Ljava/lang/CharSequence;`, and returning
/// `shared_ptr<String>` registers `()Ljava/lang/String;`, which never matches:
/// every device gets a null name, with no error. Deriving from `jnivm::String`
/// keeps it a real Java string to `GetStringUTFChars`.
class CharSequence : public String {
public:
    explicit CharSequence(const std::string& v) : String(v) {}
    static void Register(ENV* env) { env->GetClass<CharSequence>("java/lang/CharSequence"); }
};

inline std::shared_ptr<CharSequence> chars(const std::string& v) {
    return std::make_shared<CharSequence>(v);
}

// ------------------------------------------------- android.media constants
//
// The documented values from AOSP's public `android.media` API, written out
// because there is no Android SDK in this tree.

constexpr jint GET_DEVICES_INPUTS = 0x0001;
constexpr jint GET_DEVICES_OUTPUTS = 0x0002;

constexpr jint TYPE_UNKNOWN = 0;
constexpr jint TYPE_BUILTIN_SPEAKER = 2;
constexpr jint TYPE_WIRED_HEADSET = 3;
constexpr jint TYPE_WIRED_HEADPHONES = 4;
constexpr jint TYPE_BLUETOOTH_SCO = 7;
constexpr jint TYPE_BLUETOOTH_A2DP = 8;
constexpr jint TYPE_HDMI = 9;
constexpr jint TYPE_USB_DEVICE = 11;
constexpr jint TYPE_BUILTIN_MIC = 15;
constexpr jint TYPE_USB_HEADSET = 22;

constexpr jint ENCODING_PCM_16BIT = 2;

constexpr jint AUDIO_RECORD_STATE_UNINITIALIZED = 0;
constexpr jint AUDIO_RECORD_STATE_INITIALIZED = 1;
constexpr jint RECORDSTATE_STOPPED = 1;
constexpr jint RECORDSTATE_RECORDING = 3;

/// Android's own default and the rate WebRTC's voice engine asks for. Used
/// wherever a rate has to be reported before a stream exists to ask.
constexpr jint DEFAULT_SAMPLE_RATE = 48000;

bool contains(const std::string& haystack, const char* needle) {
    return haystack.find(needle) != std::string::npos;
}

/// Lowercased copy, so the name matching below does not have to guess at
/// PipeWire's capitalisation (`HiFi__HDMI1__sink`, `hdmi-stereo`, `Speaker`).
std::string lower(const std::string& s) {
    std::string out = s;
    for (char& c : out) {
        if (c >= 'A' && c <= 'Z') c = static_cast<char>(c - 'A' + 'a');
    }
    return out;
}

/// PipeWire describes a node by how it is plugged in and Android by what it is,
/// so this is interpretive: where nothing settles it, answer `TYPE_UNKNOWN`
/// rather than a plausible constant.
///
/// The signals, most trustworthy first: `object.path`'s SPA prefix (`bluez5:`
/// is only Bluetooth, and a user cannot rename it); `node.name`'s naming
/// convention (`.usb-`, `.pci-`, `hdmi`, `speaker`, `headset`, `mic`), which is
/// not guaranteed; and direction between the Bluetooth types, since a Bluetooth
/// *source* is SCO by construction.
jint android_device_type(const audio::DeviceInfo& d) {
    const std::string path = lower(d.object_path);
    const std::string name = lower(d.node_name);
    const std::string nick = lower(d.nick);

    if (path.rfind("bluez5:", 0) == 0 || contains(name, "bluez_")) {
        return d.is_source ? TYPE_BLUETOOTH_SCO : TYPE_BLUETOOTH_A2DP;
    }
    if (contains(name, "hdmi") || contains(nick, "hdmi")) {
        // Android has no "DisplayPort"; HDMI is the constant it routes
        // display audio through, and a DP output is the same path here.
        return TYPE_HDMI;
    }
    if (contains(name, ".usb-") || contains(path, "usb")) {
        if (contains(name, "headset") || contains(nick, "headset")) return TYPE_USB_HEADSET;
        return TYPE_USB_DEVICE;
    }
    if (contains(name, "headset") || contains(nick, "headset")) return TYPE_WIRED_HEADSET;
    if (contains(name, "headphone") || contains(nick, "headphone")) return TYPE_WIRED_HEADPHONES;
    if (d.is_source && (contains(name, "mic") || contains(nick, "mic"))) return TYPE_BUILTIN_MIC;
    if (!d.is_source && (contains(name, "speaker") || contains(nick, "speaker"))) {
        return TYPE_BUILTIN_SPEAKER;
    }
    // Line inputs, virtual sinks, unrecognised UCM profiles.
    return TYPE_UNKNOWN;
}

// ------------------------------------------------ android.media.AudioDeviceInfo

/// `android.media.AudioDeviceInfo`
///
/// A snapshot, as Android's immutable one is: a getter that re-queried the
/// session could report a different device from the one the caller holds.
class AudioDeviceInfo : public Object {
public:
    jint id = 0;
    jint type = TYPE_UNKNOWN;
    bool source = false;
    std::string productName;

    /// The rates Cordial accepts from Roblox and honours; PipeWire converts, so
    /// they are not the device's native rate.
    static std::shared_ptr<jnivm::Array<jint>> rates(ENV*, Object*) {
        static const jint kRates[] = {8000, 11025, 16000, 22050, 32000, 44100, 48000};
        auto out = std::make_shared<jnivm::Array<jint>>(
            static_cast<jsize>(sizeof(kRates) / sizeof(kRates[0])));
        std::memcpy(out->getArray(), kRates, sizeof(kRates));
        return out;
    }

    static std::shared_ptr<jnivm::Array<jint>> channels(ENV*, Object*) {
        static const jint kCounts[] = {1, 2};
        auto out = std::make_shared<jnivm::Array<jint>>(2);
        std::memcpy(out->getArray(), kCounts, sizeof(kCounts));
        return out;
    }

    /// S16 only: `CaptureStream` negotiates nothing else and `PlaybackStream`
    /// refuses a layout it cannot describe, so advertising float or 8-bit would
    /// be a promise the backend breaks.
    static std::shared_ptr<jnivm::Array<jint>> encodings(ENV*, Object*) {
        auto out = std::make_shared<jnivm::Array<jint>>(1);
        out->getArray()[0] = ENCODING_PCM_16BIT;
        return out;
    }

    static jint getId(ENV*, Object* self) { return self_of(self)->id; }
    static jint getType(ENV*, Object* self) { return self_of(self)->type; }
    static jboolean isSource(ENV*, Object* self) { return self_of(self)->source; }

    /// PipeWire's `node.description` verbatim, the string the user's volume
    /// control shows, so the entry is recognisable.
    static std::shared_ptr<CharSequence> getProductName(ENV*, Object* self) {
        return chars(self_of(self)->productName);
    }

    /// The same under `()Ljava/lang/String;`, registered beside the declared
    /// `CharSequence` one because a missed descriptor fails silently.
    static std::shared_ptr<String> getProductNameStr(ENV*, Object* self) {
        return str(self_of(self)->productName);
    }

    static void Register(ENV* env) {
        env->GetClass<AudioDeviceInfo>("android/media/AudioDeviceInfo");
        auto c = env->GetClass("android/media/AudioDeviceInfo");
        c->HookInstanceFunction(env, "getId", &AudioDeviceInfo::getId);
        c->HookInstanceFunction(env, "getType", &AudioDeviceInfo::getType);
        c->HookInstanceFunction(env, "isSource", &AudioDeviceInfo::isSource);
        c->HookInstanceFunction(env, "getProductName", &AudioDeviceInfo::getProductName);
        c->HookInstanceFunction(env, "getProductName", &AudioDeviceInfo::getProductNameStr);
        c->HookInstanceFunction(env, "getSampleRates", &AudioDeviceInfo::rates);
        c->HookInstanceFunction(env, "getChannelCounts", &AudioDeviceInfo::channels);
        c->HookInstanceFunction(env, "getEncodings", &AudioDeviceInfo::encodings);
    }

private:
    static AudioDeviceInfo* self_of(Object* o) {
        static AudioDeviceInfo fallback;
        auto* d = dynamic_cast<AudioDeviceInfo*>(o);
        return d ? d : &fallback;
    }
};

std::shared_ptr<AudioDeviceInfo> make_device_info(const audio::DeviceInfo& d) {
    auto info = std::make_shared<AudioDeviceInfo>();
    info->id = static_cast<jint>(d.id);
    info->source = d.is_source;
    info->type = android_device_type(d);
    info->productName = !d.description.empty() ? d.description
                        : !d.nick.empty()      ? d.nick
                                                : d.node_name;
    return info;
}

/// The node name of the default source, or empty. Read when recording starts,
/// so a changed desktop default is picked up without a restart.
std::string default_source_node_name() {
    for (const audio::DeviceInfo& d : audio::enumerate_devices()) {
        if (d.is_source && d.is_default) return d.node_name;
    }
    return {};
}

/// Where a recording about to open should connect: the source chosen in
/// Settings (`CORDIAL_AUDIO_SOURCE`) if present, else the current default.
/// Enumeration only, opens no stream.
std::string source_node_name_for_recording() {
    std::string chosen = audio::resolve_input_target(audio::configured_input_device());
    return chosen.empty() ? default_source_node_name() : chosen;
}

// ---------------------------------------------------- android.media.AudioManager

/// `android.media.AudioManager`
///
/// Only methods the dex declares and that have a truthful answer here. Bluetooth
/// SCO (`startBluetoothSco`, `setBluetoothScoOn`, `isBluetoothScoOn`) is left
/// unimplemented, not answered `false`: PipeWire has no equivalent, and `false`
/// would claim to know the hardware state.
class AudioManager : public Object {
public:
    /// `getDevices(int flags)`: the device list.
    ///
    /// The default device comes first in each direction, since `AudioDeviceInfo`
    /// has no `isDefault()`. **`INFERRED`** that a caller taking element zero
    /// gets the host default; nothing has been seen calling this. Routing does
    /// not depend on the order.
    static std::shared_ptr<jnivm::Array<AudioDeviceInfo>> getDevices(ENV*, Object*, jint flags) {
        const bool want_inputs = (flags & GET_DEVICES_INPUTS) != 0;
        const bool want_outputs = (flags & GET_DEVICES_OUTPUTS) != 0;

        std::vector<std::shared_ptr<AudioDeviceInfo>> chosen;
        std::vector<audio::DeviceInfo> devices = audio::enumerate_devices();
        // Two passes so defaults lead, without sorting the vector and
        // disturbing the order PipeWire reported the rest in.
        for (bool defaults_pass : {true, false}) {
            for (const audio::DeviceInfo& d : devices) {
                if (d.is_default != defaults_pass) continue;
                if (d.is_source && !want_inputs) continue;
                if (!d.is_source && !want_outputs) continue;
                chosen.push_back(make_device_info(d));
            }
        }

        auto out = std::make_shared<jnivm::Array<AudioDeviceInfo>>(static_cast<jsize>(chosen.size()));
        for (size_t i = 0; i < chosen.size(); ++i) {
            (*out)[static_cast<jint>(i)] = chosen[i];
        }
        // Once. `--dump-classes` lists this class because Cordial registered it,
        // so only this shows that Roblox asks for the device list at all.
        static bool announced = false;
        if (!announced) {
            announced = true;
            cordial_logf(CORDIAL_LOG_DEBUG, "audio",
                "AudioManager.getDevices(0x%X) called by the engine; "
                "answering with %zu of %zu PipeWire device(s), default first.",
                flags, chosen.size(), devices.size());
        }
        return out;
    }

    /// `getCommunicationDevice()`: the default source, which is what a capture
    /// stream naming no target connects to. Null when the session names no
    /// default, rather than an arbitrary source.
    static std::shared_ptr<AudioDeviceInfo> getCommunicationDevice(ENV*, Object*) {
        static bool announced = false;
        if (!announced) {
            announced = true;
            cordial_logf(CORDIAL_LOG_DEBUG, "audio",
                "AudioManager.getCommunicationDevice called by the "
                "engine.");
        }
        for (const audio::DeviceInfo& d : audio::enumerate_devices()) {
            if (d.is_source && d.is_default) return make_device_info(d);
        }
        return nullptr;
    }

    static jboolean isMicrophoneMute(ENV*, Object*) {
        // Whether Cordial is muting the microphone, which it cannot. Not the
        // host's mute state, which `setMicrophoneMute` could not change.
        return false;
    }

    static jboolean isVolumeFixed(ENV*, Object*) {
        // The host's mixer is adjustable, per stream, and `SLVolumeItf`
        // already routes Roblox's own volume changes to it.
        return false;
    }

    static jboolean isSpeakerphoneOn(ENV*, Object*) {
        // A desktop has no earpiece to be the alternative to a speakerphone,
        // so audio is always going to what Android would call the speaker.
        return true;
    }

    static jboolean isMusicActive(ENV*, Object*) {
        // Unknown without watching every other client's streams. Roblox ducks
        // its audio on this, so false keeps it playing normally.
        return false;
    }

    static void Register(ENV* env) {
        env->GetClass<AudioManager>("android/media/AudioManager");
        auto c = env->GetClass("android/media/AudioManager");
        c->HookInstanceFunction(env, "getDevices", &AudioManager::getDevices);
        c->HookInstanceFunction(env, "getCommunicationDevice", &AudioManager::getCommunicationDevice);
        c->HookInstanceFunction(env, "isMicrophoneMute", &AudioManager::isMicrophoneMute);
        c->HookInstanceFunction(env, "isVolumeFixed", &AudioManager::isVolumeFixed);
        c->HookInstanceFunction(env, "isSpeakerphoneOn", &AudioManager::isSpeakerphoneOn);
        c->HookInstanceFunction(env, "isMusicActive", &AudioManager::isMusicActive);
    }
};

// ----------------------------------------------------- android.media.AudioRecord

/// `android.media.AudioRecord`
///
/// The gate itself. Constructing one opens nothing; only `startRecording()`
/// does, and `stop()` and `release()` both close. The static `getMinBufferSize`
/// is reached before a caller decides to record, so it must not touch the
/// microphone either.
class AudioRecord : public Object {
public:
    audio::CaptureStream capture;
    jint sampleRate = DEFAULT_SAMPLE_RATE;
    jint channelCount = 1;
    jint bufferSizeBytes = 0;
    std::atomic<jint> recordState{RECORDSTATE_STOPPED};
    std::string targetNode;

    /// `AudioRecord(int audioSource, int sampleRateInHz, int channelConfig,
    ///              int audioFormat, int bufferSizeInBytes)`
    ///
    /// `channelConfig` is `CHANNEL_IN_MONO` (0x10) or `CHANNEL_IN_STEREO`
    /// (0x0c), not a channel count.
    static std::shared_ptr<AudioRecord> ctor(ENV*, Class*, jint /*audioSource*/, jint sampleRateInHz,
                                              jint channelConfig, jint audioFormat,
                                              jint bufferSizeInBytes) {
        auto r = std::make_shared<AudioRecord>();
        // Every time, not once: each is a recorder that could open the
        // microphone, and the log should let them be counted.
        cordial_logf(CORDIAL_LOG_DEBUG, "audio",
            "android.media.AudioRecord constructed (%d Hz, "
            "channelConfig 0x%X, format %d); no capture stream until startRecording.",
            sampleRateInHz, channelConfig, audioFormat);
        r->sampleRate = sampleRateInHz > 0 ? sampleRateInHz : DEFAULT_SAMPLE_RATE;
        r->channelCount = channelConfig == 0x0c ? 2 : 1;
        r->bufferSizeBytes = bufferSizeInBytes > 0 ? bufferSizeInBytes : 4096;
        if (audioFormat != ENCODING_PCM_16BIT) {
            // Reported now, at construction, rather than by producing silence
            // later. `getState()` staying UNINITIALIZED is how AudioRecord
            // says this, and every caller checks it before recording.
            cordial_logf(CORDIAL_LOG_ERROR, "audio",
                "AudioRecord asked for encoding %d; only "
                "ENCODING_PCM_16BIT (2) is supported, so this recorder reports "
                "STATE_UNINITIALIZED and will not open the microphone.", audioFormat);
            r->sampleRate = 0; // makes getState() report UNINITIALIZED, below
        }
        return r;
    }

    static jint getMinBufferSize(ENV*, Class*, jint sampleRateInHz, jint channelConfig,
                                  jint /*audioFormat*/) {
        const jint channels = channelConfig == 0x0c ? 2 : 1;
        const jint rate = sampleRateInHz > 0 ? sampleRateInHz : DEFAULT_SAMPLE_RATE;
        // 20 ms of S16, WebRTC's callback period. PipeWire has no hardware
        // period to report, and this is the smallest buffer this file keeps fed.
        return channels * 2 * rate / 50;
    }

    static jint getState(ENV*, Object* self) {
        auto* r = as(self);
        return (r && r->sampleRate > 0) ? AUDIO_RECORD_STATE_INITIALIZED
                                         : AUDIO_RECORD_STATE_UNINITIALIZED;
    }
    static jint getRecordingState(ENV*, Object* self) {
        auto* r = as(self);
        return r ? r->recordState.load() : RECORDSTATE_STOPPED;
    }
    static jint getSampleRate(ENV*, Object* self) {
        auto* r = as(self);
        return r ? r->sampleRate : 0;
    }
    static jint getChannelCount(ENV*, Object* self) {
        auto* r = as(self);
        return r ? r->channelCount : 0;
    }
    static jint getAudioFormat(ENV*, Object*) { return ENCODING_PCM_16BIT; }
    static jint getBufferSizeInFrames(ENV*, Object* self) {
        auto* r = as(self);
        if (!r || r->channelCount == 0) return 0;
        return r->bufferSizeBytes / (r->channelCount * 2);
    }
    static jint getAudioSessionId(ENV*, Object*) {
        // Android uses this to tie effects (AEC, NS) to a recording session.
        // There are no such effects here to tie anything to, and zero is the
        // documented "no session" value rather than an id that would imply one.
        return 0;
    }

    /// **This opens the microphone.** See the rule at the top of this file.
    static void startRecording(ENV*, Object* self) {
        auto* r = as(self);
        if (!r || r->sampleRate <= 0) return;
        if (r->capture.is_open()) return;
        r->targetNode = source_node_name_for_recording();
        if (!r->capture.open(static_cast<uint32_t>(r->sampleRate),
                             static_cast<uint32_t>(r->channelCount), r->targetNode)) {
            // Stays STOPPED: reporting RECORDING with no stream would leave the
            // caller reading zero bytes for ever.
            cordial_logf(CORDIAL_LOG_ERROR, "audio",
                "AudioRecord.startRecording could not open a "
                "capture stream; staying stopped rather than reporting a recording that "
                "is not happening.");
            return;
        }
        r->recordState.store(RECORDSTATE_RECORDING);
    }

    static void stop(ENV*, Object* self) {
        auto* r = as(self);
        if (!r) return;
        r->recordState.store(RECORDSTATE_STOPPED);
        r->capture.close();
    }

    static void release(ENV*, Object* self) {
        // Android permits release() without stop(), and a released recorder
        // must not hold the device. `close()` is idempotent.
        stop(nullptr, self);
    }

    /// `read(ByteBuffer audioBuffer, int sizeInBytes)`
    static jint read(ENV*, Object* self, std::shared_ptr<jnivm::ByteBuffer> buffer,
                      jint sizeInBytes) {
        auto* r = as(self);
        if (!r || !buffer || sizeInBytes <= 0) return 0;
        void* dst = buffer->buffer;
        if (!dst) return 0;
        const jlong capacity = buffer->capacity;
        const uint32_t want =
            static_cast<uint32_t>(sizeInBytes < capacity ? sizeInBytes : capacity);
        return static_cast<jint>(r->capture.read(dst, want));
    }

    static void Register(ENV* env) {
        env->GetClass<AudioRecord>("android/media/AudioRecord");
        auto c = env->GetClass("android/media/AudioRecord");
        c->Hook(env, "<init>", &AudioRecord::ctor);
        c->Hook(env, "getMinBufferSize", &AudioRecord::getMinBufferSize);
        c->HookInstanceFunction(env, "getState", &AudioRecord::getState);
        c->HookInstanceFunction(env, "getRecordingState", &AudioRecord::getRecordingState);
        c->HookInstanceFunction(env, "getSampleRate", &AudioRecord::getSampleRate);
        c->HookInstanceFunction(env, "getChannelCount", &AudioRecord::getChannelCount);
        c->HookInstanceFunction(env, "getAudioFormat", &AudioRecord::getAudioFormat);
        c->HookInstanceFunction(env, "getBufferSizeInFrames", &AudioRecord::getBufferSizeInFrames);
        c->HookInstanceFunction(env, "getAudioSessionId", &AudioRecord::getAudioSessionId);
        c->HookInstanceFunction(env, "startRecording", &AudioRecord::startRecording);
        c->HookInstanceFunction(env, "stop", &AudioRecord::stop);
        c->HookInstanceFunction(env, "release", &AudioRecord::release);
        c->HookInstanceFunction(env, "read", &AudioRecord::read);
    }

private:
    static AudioRecord* as(Object* o) { return dynamic_cast<AudioRecord*>(o); }
};

// ---------------------------------------------------------- WebRTC JNI plumbing
//
// Shared by the three classes below.

/// Convert a C++ object into the `jobject` libjnivm expects, as in
/// `init_params.cpp`: a bare `Object*` has no `clazz` and every lookup on it
/// fails. Needed to hand `this` to a raw native function as `jobject thiz`.
template <class T>
static auto to_jni(ENV* env, const std::shared_ptr<T>& p) {
    return jnivm::JNITypes<std::shared_ptr<T>>::ToJNIType(env, p);
}

/// Look up a native function pointer the *engine* registered on its own class
/// with `RegisterNatives`.
///
/// WebRTC binds its natives this way, and libjnivm's `CallVoidMethod` cannot
/// reach them (`AllowNative` is false for `GetMethodID`, and `RegisterNatives`
/// never sets `nativehandle`), so this reads `Class::natives`. Null when nothing
/// has registered the name yet.
void* find_registered_native(ENV* env, const char* class_name, const char* method_name) {
    auto cls = env->GetClass(class_name);
    if (!cls) return nullptr;
    std::lock_guard<std::mutex> lock(cls->mtx);
    auto it = cls->natives.find(method_name);
    return it == cls->natives.end() ? nullptr : it->second;
}

// Defined after `WebRtcAudioManager`. Returns whether the engine's audio device
// module actually received the parameters, which `init()` reports back.
bool cache_audio_parameters(ENV* env, Object* self, jlong native_audio_manager);

// ------------------------------------- org.webrtc.voiceengine.WebRtcAudioManager

/// Set by `WebRtcAudioManager.setMicrophoneMute` and honoured by
/// `WebRtcAudioRecord`'s pump. Process-wide, as real WebRTC's is.
std::atomic<bool> microphoneMuted{false};

/// `org.webrtc.voiceengine.WebRtcAudioManager`
///
/// WebRTC asks Java for the platform's audio parameters once and builds its
/// audio device module around the answers.
///
/// **UNVERIFIED** with a live voice call, including whether WebRTC treats either
/// half failing as fatal to the other (one refused `openStream` costs FMOD every
/// later path, see `aaudio.cpp`). If a direction never starts in a voice session,
/// check that first.
class WebRtcAudioManager : public Object {
public:
    /// The engine's handle from `<init>(J)V`, passed back through
    /// `nativeCacheAudioParameters`. libjnivm builds the object whether or not
    /// `<init>` is hooked, so without the hook this is lost with no error.
    jlong nativeAudioManager = 0;

    static std::shared_ptr<WebRtcAudioManager> ctor(ENV*, Class*, jlong native_audio_manager) {
        auto m = std::make_shared<WebRtcAudioManager>();
        m->nativeAudioManager = native_audio_manager;
        return m;
    }

    /// `init()`. Hands the parameters to the engine's audio device module and
    /// reports **whether that happened**. Do not return `true` regardless: an
    /// unregistered `nativeCacheAudioParameters` would send the module on with
    /// parameters it never got.
    static jboolean init(ENV* env, Object* self) {
        auto* m = as(self);
        const bool cached = cache_audio_parameters(env, self, m ? m->nativeAudioManager : 0);
        static bool said = false;
        if (!said) {
            said = true;
            cordial_logf(CORDIAL_LOG_DEBUG, "audio",
                "WebRtcAudioManager.init reports %s: WebRtcAudioTrack "
                "implements the downlink and WebRtcAudioRecord implements the uplink, so a voice "
                "session can both send and receive.", cached ? "success" : "failure");
        }
        return cached;
    }

    static void dispose(ENV*, Object*) {}

    static void setMicrophoneMute(ENV*, Object*, jboolean mute) {
        microphoneMuted.store(mute);
        cordial_logf(CORDIAL_LOG_DEBUG, "audio", "WebRtcAudioManager.setMicrophoneMute(%d)", mute != 0);
    }

    static jint getNativeOutputSampleRate(ENV*, Object*) { return DEFAULT_SAMPLE_RATE; }
    static jint getSampleRateForApiLevel(ENV*, Object*) { return DEFAULT_SAMPLE_RATE; }

    // Mono in both directions: `CaptureStream` is opened mono for voice, and
    // claiming stereo would have WebRTC size its buffers for frames that never
    // arrive.
    static jboolean getStereoInput(ENV*, Class*) { return false; }
    static jboolean getStereoOutput(ENV*, Class*) { return false; }

    /// 10 ms at 48 kHz, WebRTC's frame size and the period this backend
    /// delivers; PipeWire has no fixed hardware period.
    static jint getLowLatencyInputFramesPerBuffer(ENV*, Object*) { return DEFAULT_SAMPLE_RATE / 100; }
    static jint getLowLatencyOutputFramesPerBuffer(ENV*, Object*) { return DEFAULT_SAMPLE_RATE / 100; }
    static jint getMinInputFrameSize(ENV*, Class*, jint sampleRate, jint channels) {
        return (sampleRate > 0 ? sampleRate : DEFAULT_SAMPLE_RATE) / 100 *
               (channels > 0 ? channels : 1);
    }
    static jint getMinOutputFrameSize(ENV*, Class*, jint sampleRate, jint channels) {
        return getMinInputFrameSize(nullptr, nullptr, sampleRate, channels);
    }

    // Android's hardware audio effects, none here. Claiming one would make
    // WebRTC switch off its software echo cancellation, heard as echo.
    static jboolean isAcousticEchoCancelerSupported(ENV*, Class*) { return false; }
    static jboolean isNoiseSuppressorSupported(ENV*, Class*) { return false; }
    static jboolean isLowLatencyInputSupported(ENV*, Object*) { return false; }
    static jboolean isLowLatencyOutputSupported(ENV*, Object*) { return false; }
    static jboolean isProAudioSupported(ENV*, Object*) { return false; }
    static jboolean isAAudioSupported(ENV*, Object*) { return false; }
    static jboolean hasEarpiece(ENV*, Object*) { return false; }
    static jboolean isCommunicationModeEnabled(ENV*, Object*) { return false; }
    static jboolean isDeviceBlacklistedForOpenSLESUsage(ENV*, Object*) { return false; }

    static void Register(ENV* env) {
        env->GetClass<WebRtcAudioManager>("org/webrtc/voiceengine/WebRtcAudioManager");
        auto c = env->GetClass("org/webrtc/voiceengine/WebRtcAudioManager");
        c->Hook(env, "<init>", &WebRtcAudioManager::ctor);
    // Static, per the dex's ACC_STATIC. libjnivm binds by descriptor, so hooked
    // as instance methods they register cleanly and are never reached
    // (tools/hook_descriptors.py checks this).
        c->HookInstanceFunction(env, "init", &WebRtcAudioManager::init);
        c->HookInstanceFunction(env, "dispose", &WebRtcAudioManager::dispose);
        c->HookInstanceFunction(env, "setMicrophoneMute", &WebRtcAudioManager::setMicrophoneMute);
        c->HookInstanceFunction(env, "getNativeOutputSampleRate",
                                &WebRtcAudioManager::getNativeOutputSampleRate);
        c->HookInstanceFunction(env, "getSampleRateForApiLevel",
                                &WebRtcAudioManager::getSampleRateForApiLevel);
        c->Hook(env, "getStereoInput", &WebRtcAudioManager::getStereoInput);
        c->Hook(env, "getStereoOutput", &WebRtcAudioManager::getStereoOutput);
        c->HookInstanceFunction(env, "getLowLatencyInputFramesPerBuffer",
                                &WebRtcAudioManager::getLowLatencyInputFramesPerBuffer);
        c->HookInstanceFunction(env, "getLowLatencyOutputFramesPerBuffer",
                                &WebRtcAudioManager::getLowLatencyOutputFramesPerBuffer);
        c->Hook(env, "getMinInputFrameSize",
                                &WebRtcAudioManager::getMinInputFrameSize);
        c->Hook(env, "getMinOutputFrameSize",
                                &WebRtcAudioManager::getMinOutputFrameSize);
        c->Hook(env, "isAcousticEchoCancelerSupported",
                                &WebRtcAudioManager::isAcousticEchoCancelerSupported);
        c->Hook(env, "isNoiseSuppressorSupported",
                                &WebRtcAudioManager::isNoiseSuppressorSupported);
        c->HookInstanceFunction(env, "isLowLatencyInputSupported",
                                &WebRtcAudioManager::isLowLatencyInputSupported);
        c->HookInstanceFunction(env, "isLowLatencyOutputSupported",
                                &WebRtcAudioManager::isLowLatencyOutputSupported);
        c->HookInstanceFunction(env, "isProAudioSupported", &WebRtcAudioManager::isProAudioSupported);
        c->HookInstanceFunction(env, "isAAudioSupported", &WebRtcAudioManager::isAAudioSupported);
        c->HookInstanceFunction(env, "hasEarpiece", &WebRtcAudioManager::hasEarpiece);
        c->HookInstanceFunction(env, "isCommunicationModeEnabled",
                                &WebRtcAudioManager::isCommunicationModeEnabled);
        c->HookInstanceFunction(env, "isDeviceBlacklistedForOpenSLESUsage",
                                &WebRtcAudioManager::isDeviceBlacklistedForOpenSLESUsage);
    }

private:
    static WebRtcAudioManager* as(Object* o) { return dynamic_cast<WebRtcAudioManager*>(o); }
};

/// `nativeCacheAudioParameters`, called once from `WebRtcAudioManager::init`.
///
/// The descriptor `(IIIZZZZZZZIIJ)V` is from the dex. **What each position means
/// is `INFERRED`** from WebRTC's public
/// `WebRtcAudioManager.storeAudioParameters()`: sample rate, output and input
/// channels, hardware AEC/AGC/NS, low latency output and input, pro audio,
/// AAudio, output and input buffer sizes, native handle.
///
/// Logs once and returns false if `RegisterNatives` has not reached the class.
bool cache_audio_parameters(ENV* env, Object* self, jlong native_audio_manager) {
    void* fn = find_registered_native(env, "org/webrtc/voiceengine/WebRtcAudioManager",
                                       "nativeCacheAudioParameters");
    if (!fn) {
        cordial_logf(CORDIAL_LOG_WARN, "audio",
            "WebRtcAudioManager.init: nativeCacheAudioParameters was "
            "never registered by the engine; its own audio device module will not have these "
            "figures cached, and init() is told so rather than reporting success anyway.");
        return false;
    }
    using CacheFn = void (*)(JNIEnv*, jobject, jint, jint, jint, jboolean, jboolean, jboolean,
                              jboolean, jboolean, jboolean, jboolean, jint, jint, jlong);
    JNIEnv* jni = env->GetJNIEnv();
    jobject thiz = (jobject)to_jni(env, self->shared_from_this());
    constexpr jint kBufferFrames = DEFAULT_SAMPLE_RATE / 100; // 10 ms, matching the getters above
    reinterpret_cast<CacheFn>(fn)(jni, thiz,
        DEFAULT_SAMPLE_RATE, // sampleRate
        1,                   // outputChannels (mono)
        1,                   // inputChannels (mono)
        JNI_FALSE,           // hardwareAEC
        JNI_FALSE,           // hardwareAGC
        JNI_FALSE,           // hardwareNS
        JNI_FALSE,           // lowLatencyOutput
        JNI_FALSE,           // lowLatencyInput
        JNI_FALSE,           // proAudio
        JNI_FALSE,           // aAudio
        kBufferFrames,       // outputBufferSize, in frames
        kBufferFrames,       // inputBufferSize, in frames
        native_audio_manager);
    return true;
}

// -------------------------------------- org.webrtc.voiceengine.WebRtcAudioRecord

/// `org.webrtc.voiceengine.WebRtcAudioRecord`: Roblox's voice microphone path,
/// so the rule at the top of this file has to hold here. `capture` is opened
/// only by `startRecording` and closed by `stopRecording`,
/// `releaseAudioResources` and the destructor. `CaptureStream::read` never
/// blocks, so the pull loop polls every 2 ms.
///
/// Method descriptors are from the dex. That `initRecording` returns the
/// capacity of a 10 ms direct buffer and a thread calls `nativeDataIsRecorded`
/// once per full frame is **`INFERRED`** from WebRTC's public
/// `WebRtcAudioRecord.java`.
class WebRtcAudioRecord : public Object {
public:
    audio::CaptureStream capture;

    /// The engine's own handle from `<init>(J)V`, handed back through
    /// `nativeDataIsRecorded` exactly as `WebRtcAudioTrack::nativeAudioTrack`
    /// is handed back through `nativeGetPlayoutData`.
    jlong nativeAudioRecord = 0;

    uint32_t sampleRate = DEFAULT_SAMPLE_RATE;
    uint32_t channels = 1;

    /// The address `nativeCacheDirectBufferAddress` gives the engine; valid as
    /// long as this member, whatever happens to the `jobject` wrapping it.
    std::unique_ptr<uint8_t[]> recordBuffer;
    uint32_t bufferBytes = 0;

    std::thread pump;
    std::atomic<bool> recording{false};
    std::string targetNode;

    static std::shared_ptr<WebRtcAudioRecord> ctor(ENV*, Class*, jlong native_audio_record) {
        auto r = std::make_shared<WebRtcAudioRecord>();
        r->nativeAudioRecord = native_audio_record;
        return r;
    }

    /// `initRecording(sampleRate, channels)`. Allocates the direct buffer and
    /// hands its address to the engine. Must not touch PipeWire: the microphone
    /// opens only in `startRecording`.
    static jint initRecording(ENV* env, Object* self, jint sample_rate, jint num_channels) {
        auto* r = as(self);
        if (!r || sample_rate <= 0 || num_channels <= 0) {
            cordial_logf(CORDIAL_LOG_ERROR, "audio",
                "WebRtcAudioRecord.initRecording(%d Hz, %d ch): "
                "refusing an impossible format.", sample_rate, num_channels);
            return -1;
        }
        // With `recording` live, `run_pump` may be inside `capture.read` into
        // `recordBuffer` on another thread, so reallocating it would be a
        // use-after-free. Refuse; real WebRTC stops before initialising again.
        if (r->recording.load()) {
            cordial_logf(CORDIAL_LOG_ERROR, "audio",
                "WebRtcAudioRecord.initRecording(%d Hz, %d ch): called "
                "while already recording; reallocating recordBuffer now would free memory the "
                "pump thread may be reading, so refusing rather than risking a use-after-free.",
                sample_rate, num_channels);
            return -1;
        }
        void* cache_fn = find_registered_native(
            env, "org/webrtc/voiceengine/WebRtcAudioRecord", "nativeCacheDirectBufferAddress");
        if (!cache_fn) {
            cordial_logf(CORDIAL_LOG_ERROR, "audio",
                "WebRtcAudioRecord.initRecording: "
                "nativeCacheDirectBufferAddress was never registered by the engine, so there is "
                "nobody on the other end of a buffer this would hand over; refusing rather than "
                "opening a microphone nothing will ever read from.");
            return -1;
        }
        r->sampleRate = static_cast<uint32_t>(sample_rate);
        r->channels = static_cast<uint32_t>(num_channels);
        // 10 ms, WebRTC's own frame period and the same figure
        // `WebRtcAudioTrack::initPlayout` and `WebRtcAudioManager`'s
        // low-latency getters above already agree on.
        uint32_t frames = r->sampleRate / 100;
        if (frames == 0) frames = 1;
        r->bufferBytes = frames * r->channels * 2; // S16
        r->recordBuffer = std::make_unique<uint8_t[]>(r->bufferBytes);
        std::memset(r->recordBuffer.get(), 0, r->bufferBytes);

        JNIEnv* jni = env->GetJNIEnv();
        jobject jbuf = jni->NewDirectByteBuffer(r->recordBuffer.get(),
                                                 static_cast<jlong>(r->bufferBytes));
        jobject thiz = (jobject)to_jni(env, r->shared_from_this());
        using CacheFn = void (*)(JNIEnv*, jobject, jobject, jlong);
        reinterpret_cast<CacheFn>(cache_fn)(jni, thiz, jbuf, r->nativeAudioRecord);

        cordial_logf(CORDIAL_LOG_DEBUG, "audio",
            "WebRtcAudioRecord.initRecording(%d Hz, %d ch): %u byte "
            "buffer cached with the engine; no capture stream until startRecording.",
            sample_rate, num_channels, r->bufferBytes);
        return static_cast<jint>(r->bufferBytes);
    }

    /// **This opens the microphone.** See the rule at the top of this file.
    static jboolean startRecording(ENV* env, Object* self) {
        auto* r = as(self);
        if (!r || !r->recordBuffer) {
            cordial_logf(CORDIAL_LOG_WARN, "audio",
                "WebRtcAudioRecord.startRecording called before a "
                "successful initRecording; refusing.");
            return false;
        }
        if (r->recording.load()) return true;
        // A pump that gave up by itself closes the stream it had, and has to be
        // joined before another takes its place.
        if (r->pump.joinable()) r->pump.join();
        void* data_fn = find_registered_native(
            env, "org/webrtc/voiceengine/WebRtcAudioRecord", "nativeDataIsRecorded");
        if (!data_fn) {
            cordial_logf(CORDIAL_LOG_ERROR, "audio",
                "WebRtcAudioRecord.startRecording: nativeDataIsRecorded "
                "was never registered by the engine; there is nowhere to deliver samples, so "
                "refusing rather than opening a microphone that would record into nothing.");
            return false;
        }
        // Read now, as in `AudioRecord::startRecording`.
        r->targetNode = source_node_name_for_recording();
        if (!r->capture.open(r->sampleRate, r->channels, r->targetNode)) {
            cordial_logf(CORDIAL_LOG_ERROR, "audio",
                "WebRtcAudioRecord.startRecording could not open a "
                "capture stream; staying stopped rather than reporting a recording that is not "
                "happening.");
            return false;
        }
        r->recording.store(true);
        // Captures a `shared_ptr`, not `this`, for the identical reason
        // `WebRtcAudioTrack::startPlayout` does: the pump must not outlive the
        // object it reads `recordBuffer`/`nativeAudioRecord` off.
        auto self_ref = std::static_pointer_cast<WebRtcAudioRecord>(r->shared_from_this());
        r->pump = std::thread([self_ref, data_fn] { self_ref->run_pump(data_fn); });
        cordial_logf(CORDIAL_LOG_INFO, "audio",
            "WebRtcAudioRecord.startRecording: microphone opened at "
            "%u Hz, %u channel(s).", r->sampleRate, r->channels);
        return true;
    }

    static jboolean stopRecording(ENV*, Object* self) {
        if (auto* r = as(self)) r->stop();
        return true;
    }

    /// Releases the underlying `AudioRecord`. `stop()` is idempotent, so this
    /// needs no logic of its own.
    static void releaseAudioResources(ENV*, Object* self) {
        if (auto* r = as(self)) r->stop();
    }

    // Both report that the hardware effect is unavailable, matching
    // WebRtcAudioManager above. WebRTC falls back to its own software AEC/NS,
    // which is the outcome that actually works here.
    static jboolean enableBuiltInAEC(ENV*, Object*, jboolean) { return false; }
    static jboolean enableBuiltInNS(ENV*, Object*, jboolean) { return false; }

    static jint getDefaultAudioSource(ENV*, Class*) {
        return 7; // MediaRecorder.AudioSource.VOICE_COMMUNICATION
    }

    static void Register(ENV* env) {
        env->GetClass<WebRtcAudioRecord>("org/webrtc/voiceengine/WebRtcAudioRecord");
        auto c = env->GetClass("org/webrtc/voiceengine/WebRtcAudioRecord");
        c->Hook(env, "<init>", &WebRtcAudioRecord::ctor);
        c->HookInstanceFunction(env, "initRecording", &WebRtcAudioRecord::initRecording);
        c->HookInstanceFunction(env, "startRecording", &WebRtcAudioRecord::startRecording);
        c->HookInstanceFunction(env, "stopRecording", &WebRtcAudioRecord::stopRecording);
        c->HookInstanceFunction(env, "releaseAudioResources",
                                &WebRtcAudioRecord::releaseAudioResources);
        c->HookInstanceFunction(env, "enableBuiltInAEC", &WebRtcAudioRecord::enableBuiltInAEC);
        c->HookInstanceFunction(env, "enableBuiltInNS", &WebRtcAudioRecord::enableBuiltInNS);
        c->Hook(env, "getDefaultAudioSource", &WebRtcAudioRecord::getDefaultAudioSource);
    }

    /// Stops the pump and closes the capture stream. Idempotent; the destructor
    /// calls it too, because a dropped object must not leave the microphone open.
    ///
    /// **Join `pump` unconditionally, even if recording already stopped:**
    /// `run_pump`'s guard can clear `recording` itself, and destroying a
    /// still-joinable thread calls `std::terminate()`.
    ///
    /// No self-join guard is needed (unlike `opensles.cpp`'s `stop_capture`):
    /// `nativeDataIsRecorded` does not call back into `stopRecording`.
    void stop() {
        const bool was_recording = recording.exchange(false);
        if (pump.joinable()) pump.join();
        capture.close(); // idempotent; covers a stop before any start
        if (was_recording) {
            cordial_logf(CORDIAL_LOG_INFO, "audio",
                "WebRtcAudioRecord: microphone closed.");
        }
    }

    ~WebRtcAudioRecord() { stop(); }

private:
    static WebRtcAudioRecord* as(Object* o) { return dynamic_cast<WebRtcAudioRecord*>(o); }

    /// Stands in for WebRTC's `AudioRecordThread.run()`, until `stop()` clears
    /// `recording`.
    ///
    /// **Every exit must close `capture`**, or an early return leaves the
    /// microphone open. The guard's destructor does it; keep it that way.
    void run_pump(void* data_fn) {
        // Closes `capture` and clears `recording` on every exit. After `stop()`,
        // the close is a no-op.
        struct PumpCloser {
            WebRtcAudioRecord* self;
            ~PumpCloser() {
                self->recording.store(false);
                self->capture.close();
            }
        } closer{this};

        // A new thread has to be attached to the `JavaVM`, which
        // `process_env()` does (`jni_shim.cpp`), or every JNI call finds nothing.
        auto* thread_env = cordial::process_env();
        if (!thread_env) {
            cordial_logf(CORDIAL_LOG_ERROR, "audio",
                "WebRtcAudioRecord pump: could not attach to the "
                "process JavaVM; recording stops here.");
            return; // `closer` clears `recording` and closes `capture` here.
        }
        JNIEnv* jni = thread_env->GetJNIEnv();
        jobject thiz = (jobject)to_jni(thread_env, shared_from_this());
        using DataIsRecordedFn = void (*)(JNIEnv*, jobject, jint, jlong);
        auto data_is_recorded = reinterpret_cast<DataIsRecordedFn>(data_fn);

        uint32_t filled = 0;
        while (recording.load()) {
            uint32_t got = capture.read(recordBuffer.get() + filled, bufferBytes - filled);
            filled += got;
            if (filled < bufferBytes) {
                // `CaptureStream::read` never blocks, so wait here. 2 ms is a
                // fifth of the 10 ms frame, as in `opensles.cpp`.
                std::this_thread::sleep_for(std::chrono::milliseconds(2));
                continue;
            }
            // Muted is silence rather than no callback, which is what WebRTC's
            // own record thread does: the engine's audio clock keeps running.
            if (microphoneMuted.load()) std::memset(recordBuffer.get(), 0, bufferBytes);
            // The engine reads fresh samples straight out of `recordBuffer` --
            // the same address `initRecording` cached with it -- so nothing
            // beyond the byte count and the handle is passed back.
            data_is_recorded(jni, thiz, static_cast<jint>(bufferBytes), nativeAudioRecord);
            filled = 0;
        }
    }
};

// --------------------------------------- org.webrtc.voiceengine.WebRtcAudioTrack
//
// The voice-chat downlink; the dex's only `org/webrtc` classes are the three
// `voiceengine` ones (docs/analysis/observed-java-surface.md). No live voice
// call has been run. The engine provides
// `nativeCacheDirectBufferAddress` and `nativeGetPlayoutData` through
// `RegisterNatives`, hence `find_registered_native`.
//
// The pump thread stands in for `AudioTrackThread`: pull with
// `nativeGetPlayoutData`, then block in `PlaybackStream::enqueue`, paced by the
// drain callback. Without the block it pulls as fast as the CPU allows.
//
// Method descriptors are from the dex. That `initPlayout`'s arguments are sample
// rate, channel count and a buffer-size multiplier is **`INFERRED`** from
// WebRTC's public `WebRtcAudioTrack.java`; the buffer-size arithmetic is
// Cordial's.
class WebRtcAudioTrack : public Object {
public:
    /// The engine's own handle from `<init>(J)V`, handed back on every native
    /// call below exactly as `WebRtcAudioManager::nativeAudioManager` is.
    jlong nativeAudioTrack = 0;

    uint32_t sampleRate = DEFAULT_SAMPLE_RATE;
    uint32_t channels = 1;

    /// The direct buffer's backing store, owned here: a jnivm `ByteBuffer` only
    /// wraps the pointer, so the address is valid as long as this member.
    std::unique_ptr<uint8_t[]> playoutBuffer;
    uint32_t bufferBytes = 0;

    audio::PlaybackStream stream;
    std::thread pump;
    std::atomic<bool> playing{false};

    /// Guards `owned_` and `open_` only. `stream` is never touched while it is
    /// held, see `stop()`.
    std::mutex lock_;
    std::condition_variable space_;
    bool open_ = false;
    std::vector<std::unique_ptr<uint8_t[]>> owned_;

    static std::shared_ptr<WebRtcAudioTrack> ctor(ENV*, Class*, jlong native_audio_track) {
        auto t = std::make_shared<WebRtcAudioTrack>();
        t->nativeAudioTrack = native_audio_track;
        return t;
    }

    /// `initPlayout(sampleRate, channels, bufferSizeFactor)`. Allocates the
    /// direct buffer and hands its address to the engine; opens nothing on
    /// PipeWire yet.
    static jint initPlayout(ENV* env, Object* self, jint sample_rate, jint num_channels,
                             jdouble buffer_size_factor) {
        auto* t = as(self);
        if (!t || sample_rate <= 0 || num_channels <= 0) {
            cordial_logf(CORDIAL_LOG_ERROR, "audio",
                "WebRtcAudioTrack.initPlayout(%d Hz, %d ch): refusing "
                "an impossible format.", sample_rate, num_channels);
            return -1;
        }
        void* cache_fn = find_registered_native(
            env, "org/webrtc/voiceengine/WebRtcAudioTrack", "nativeCacheDirectBufferAddress");
        if (!cache_fn) {
            cordial_logf(CORDIAL_LOG_ERROR, "audio",
                "WebRtcAudioTrack.initPlayout: "
                "nativeCacheDirectBufferAddress was never registered by the engine, so there is "
                "nobody on the other end of a buffer this would hand over; refusing rather than "
                "caching one nothing will ever fill.");
            return -1;
        }
        t->sampleRate = static_cast<uint32_t>(sample_rate);
        t->channels = static_cast<uint32_t>(num_channels);
        const double factor = buffer_size_factor > 0.0 ? buffer_size_factor : 1.0;
        // 10 ms base period, as `getLowLatencyOutputFramesPerBuffer` reports,
        // scaled by the margin the engine asked for.
        uint32_t frames = static_cast<uint32_t>((sample_rate / 100.0) * factor);
        if (frames == 0) frames = 1;
        t->bufferBytes = frames * t->channels * 2; // S16
        t->playoutBuffer = std::make_unique<uint8_t[]>(t->bufferBytes);
        std::memset(t->playoutBuffer.get(), 0, t->bufferBytes);

        JNIEnv* jni = env->GetJNIEnv();
        jobject jbuf = jni->NewDirectByteBuffer(t->playoutBuffer.get(),
                                                 static_cast<jlong>(t->bufferBytes));
        jobject thiz = (jobject)to_jni(env, t->shared_from_this());
        using CacheFn = void (*)(JNIEnv*, jobject, jobject, jlong);
        reinterpret_cast<CacheFn>(cache_fn)(jni, thiz, jbuf, t->nativeAudioTrack);

        cordial_logf(CORDIAL_LOG_DEBUG, "audio",
            "WebRtcAudioTrack.initPlayout(%d Hz, %d ch, factor=%.2f): "
            "%u byte buffer cached with the engine.", sample_rate, num_channels, factor,
            t->bufferBytes);
        return static_cast<jint>(t->bufferBytes);
    }

    /// Opens PipeWire playback for a voice session; a failure leaves nothing
    /// open.
    static jboolean startPlayout(ENV* env, Object* self) {
        auto* t = as(self);
        if (!t || !t->playoutBuffer) {
            cordial_logf(CORDIAL_LOG_WARN, "audio",
                "WebRtcAudioTrack.startPlayout called before a "
                "successful initPlayout; refusing.");
            return false;
        }
        if (t->playing.load()) return true;
        // As in `WebRtcAudioRecord::startRecording`.
        if (t->pump.joinable()) t->pump.join();
        void* pull_fn = find_registered_native(
            env, "org/webrtc/voiceengine/WebRtcAudioTrack", "nativeGetPlayoutData");
        if (!pull_fn) {
            cordial_logf(CORDIAL_LOG_ERROR, "audio",
                "WebRtcAudioTrack.startPlayout: nativeGetPlayoutData "
                "was never registered by the engine; there is nothing to pull data from, so "
                "refusing rather than opening a stream that would play silence forever.");
            return false;
        }
        if (!t->stream.open(t->sampleRate, t->channels, /*bits_per_sample=*/16,
                            /*container_bits=*/16, /*big_endian=*/false,
                            /*max_pending_buffers=*/4, audio::configured_output_device())) {
            cordial_logf(CORDIAL_LOG_ERROR, "audio",
                "WebRtcAudioTrack.startPlayout: PipeWire refused a "
                "%u Hz, %u channel S16 stream.", t->sampleRate, t->channels);
            return false;
        }
        t->stream.set_drain_callback(&WebRtcAudioTrack::drained, t);
        t->stream.set_active(true);
        {
            std::lock_guard<std::mutex> guard(t->lock_);
            t->open_ = true;
        }
        t->playing.store(true);
        // Captures a `shared_ptr`, not `this`: the pump must not outlive the
        // object it reads.
        auto self_ref = std::static_pointer_cast<WebRtcAudioTrack>(t->shared_from_this());
        t->pump = std::thread([self_ref, pull_fn] { self_ref->run_pump(pull_fn); });
        cordial_logf(CORDIAL_LOG_DEBUG, "audio",
            "WebRtcAudioTrack.startPlayout: pulling playout data at "
            "%u Hz, %u channel(s).", t->sampleRate, t->channels);
        return true;
    }

    static jboolean stopPlayout(ENV*, Object* self) {
        auto* t = as(self);
        if (t) t->stop();
        return true;
    }

    static void releaseAudioResources(ENV*, Object* self) {
        auto* t = as(self);
        if (t) t->stop();
    }

    static jint getBufferSizeInFrames(ENV*, Object* self) {
        auto* t = as(self);
        if (!t || t->channels == 0) return 0;
        return static_cast<jint>(t->bufferBytes / (t->channels * 2));
    }

    // Android's volume runs 0..`getStreamMaxVolume()` and only the ratio means
    // anything, so `setStreamVolume` normalises against this.
    static constexpr jint kVolumeSteps = 15;
    static jint getStreamMaxVolume(ENV*, Object*) { return kVolumeSteps; }
    static jint getStreamVolume(ENV*, Object*) { return kVolumeSteps; }
    static jboolean setStreamVolume(ENV*, Object* self, jint volume) {
        auto* t = as(self);
        if (!t) return false;
        const jint clamped = volume < 0 ? 0 : (volume > kVolumeSteps ? kVolumeSteps : volume);
        t->stream.set_volume_linear(static_cast<float>(clamped) / kVolumeSteps);
        return true;
    }

    /// Static in the dex: hooked as instance methods, these two register and are
    /// never called.
    ///
    /// Recorded, not acted on: nothing tracks which `WebRtcAudioTrack` to reach
    /// from a static context to call `PlaybackStream::set_mute`.
    static inline std::atomic<bool> speakerMuted{false};
    static void setSpeakerMute(ENV*, Class*, jboolean mute) { speakerMuted.store(mute); }

    /// Android's `AudioAttributes.USAGE_*`. `PlaybackStream` exposes no
    /// equivalent, so this does nothing.
    static void setAudioTrackUsageAttribute(ENV*, Class*, jint /*usage*/) {}

    static void Register(ENV* env) {
        env->GetClass<WebRtcAudioTrack>("org/webrtc/voiceengine/WebRtcAudioTrack");
        auto c = env->GetClass("org/webrtc/voiceengine/WebRtcAudioTrack");
        c->Hook(env, "<init>", &WebRtcAudioTrack::ctor);
        c->HookInstanceFunction(env, "initPlayout", &WebRtcAudioTrack::initPlayout);
        c->HookInstanceFunction(env, "startPlayout", &WebRtcAudioTrack::startPlayout);
        c->HookInstanceFunction(env, "stopPlayout", &WebRtcAudioTrack::stopPlayout);
        c->HookInstanceFunction(env, "releaseAudioResources",
                                &WebRtcAudioTrack::releaseAudioResources);
        c->HookInstanceFunction(env, "getBufferSizeInFrames",
                                &WebRtcAudioTrack::getBufferSizeInFrames);
        c->HookInstanceFunction(env, "getStreamMaxVolume", &WebRtcAudioTrack::getStreamMaxVolume);
        c->HookInstanceFunction(env, "getStreamVolume", &WebRtcAudioTrack::getStreamVolume);
        c->HookInstanceFunction(env, "setStreamVolume", &WebRtcAudioTrack::setStreamVolume);
        c->Hook(env, "setSpeakerMute", &WebRtcAudioTrack::setSpeakerMute);
        c->Hook(env, "setAudioTrackUsageAttribute", &WebRtcAudioTrack::setAudioTrackUsageAttribute);
    }

    /// Stops the pump and tears the stream down. Idempotent; the destructor calls
    /// it too.
    ///
    /// **Never call into `stream` while holding `lock_`.** `set_active`, `clear`
    /// and `close` take PipeWire's thread-loop lock, and `drained`, on that
    /// thread, takes `lock_`: an AB-BA deadlock (see `AudioDevice::close`).
    /// `enqueue` is exempt because it never blocks or takes that lock.
    ///
    /// **Join `pump` unconditionally, even if `open_` was already false:**
    /// `run_pump`'s guard can clear it itself, and destroying a joinable thread
    /// calls `std::terminate()`.
    void stop() {
        bool was_open;
        {
            std::lock_guard<std::mutex> guard(lock_);
            was_open = open_;
            open_ = false;
            playing.store(false);
            space_.notify_all();
        }
        if (pump.joinable()) pump.join();
        if (!was_open) return; // nothing left to close: never opened, or the guard got here first.
        stream.set_active(false);
        stream.clear();
        stream.close();
        {
            std::lock_guard<std::mutex> guard(lock_);
            owned_.clear();
        }
        cordial_logf(CORDIAL_LOG_DEBUG, "audio", "WebRtcAudioTrack: playout stream closed.");
    }

    ~WebRtcAudioTrack() { stop(); }

private:
    static WebRtcAudioTrack* as(Object* o) { return dynamic_cast<WebRtcAudioTrack*>(o); }

    /// Stands in for WebRTC's `AudioTrackThread.run()`, until `stop()` clears
    /// `open_` or `playing`.
    ///
    /// **Every exit must close `stream`**, or an early return leaves the
    /// `PlaybackStream` that `startPlayout` opened still connected.
    void run_pump(void* pull_fn) {
        // The same order and lock rule as `stop()`. Whichever of the two finds
        // `open_` set does the work; after a normal `stop()` this is a no-op.
        struct PumpCloser {
            WebRtcAudioTrack* self;
            ~PumpCloser() {
                {
                    std::lock_guard<std::mutex> guard(self->lock_);
                    if (!self->open_) return; // stop() got here first; already closed.
                    self->open_ = false;
                    self->playing.store(false);
                }
                self->stream.set_active(false);
                self->stream.clear();
                self->stream.close();
                {
                    std::lock_guard<std::mutex> guard(self->lock_);
                    self->owned_.clear();
                }
                cordial_logf(CORDIAL_LOG_DEBUG, "audio",
                    "WebRtcAudioTrack: playout stream closed (pump "
                    "exited without stop() -- see run_pump's own comment).");
            }
        } closer{this};

        // A new thread has to be attached to the `JavaVM`, which
        // `process_env()` does.
        auto* thread_env = cordial::process_env();
        if (!thread_env) {
            cordial_logf(CORDIAL_LOG_ERROR, "audio",
                "WebRtcAudioTrack pump: could not attach to the "
                "process JavaVM; playout stops here.");
            return; // `closer` clears `open_`/`playing` and closes `stream` here.
        }
        JNIEnv* jni = thread_env->GetJNIEnv();
        jobject thiz = (jobject)to_jni(thread_env, shared_from_this());
        using GetDataFn = void (*)(JNIEnv*, jobject, jint, jlong);
        auto get_data = reinterpret_cast<GetDataFn>(pull_fn);
        static std::atomic<uint64_t> dropped{0};

        while (playing.load()) {
            // The engine writes fresh samples straight into `playoutBuffer` --
            // the same address `initPlayout` cached with it -- so there is
            // nothing to pass back beyond asking for the next block.
            get_data(jni, thiz, static_cast<jint>(bufferBytes), nativeAudioTrack);

            std::unique_lock<std::mutex> guard(lock_);
            if (!open_) return;
            auto owned = std::make_unique<uint8_t[]>(bufferBytes);
            std::memcpy(owned.get(), playoutBuffer.get(), bufferBytes);
            uint8_t* raw = owned.get();

            // Blocking on purpose: it paces the whole path, as
            // `AudioTrack.write` does. Spinning would pull playout data as fast
            // as the CPU allows.
            const auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(500);
            bool queued = stream.enqueue(raw, bufferBytes, raw);
            while (!queued) {
                if (!open_) return;
                if (space_.wait_until(guard, deadline) == std::cv_status::timeout) break;
                queued = stream.enqueue(raw, bufferBytes, raw);
            }
            if (queued) {
                owned_.emplace_back(std::move(owned));
            } else {
                const uint64_t n = ++dropped;
                if ((n & (n - 1)) == 0) {
                    cordial_logf(CORDIAL_LOG_WARN, "audio",
                        "WebRtcAudioTrack pump: no room after 500 ms, "
                        "dropped %llu buffer(s) so far -- the playback stream is not draining.",
                        static_cast<unsigned long long>(n));
                }
            }
        }
    }

    /// Called from PipeWire's thread once an enqueued buffer has drained, as
    /// `AudioDevice::drained`.
    static void drained(void* buffer_context, void* user) {
        auto* self = static_cast<WebRtcAudioTrack*>(user);
        std::lock_guard<std::mutex> guard(self->lock_);
        for (auto it = self->owned_.begin(); it != self->owned_.end(); ++it) {
            if (it->get() == buffer_context) { self->owned_.erase(it); break; }
        }
        self->space_.notify_one();
    }
};

} // namespace

/// `CORDIAL_AUDIO_SELFTEST=1` prints the device list Roblox would be given, when
/// the audio classes are registered. It tests the backend inside `cordial-run`,
/// beside bionic's linker, libjnivm and a second libc, which `audio_probe.cpp`
/// cannot. Enumeration only: it must not be an exception to the microphone rule.
void audio_selftest() {
    if (!std::getenv("CORDIAL_AUDIO_SELFTEST")) return;
    std::vector<audio::DeviceInfo> devices = audio::enumerate_devices();
    cordial_logf(CORDIAL_LOG_INFO, "audio",
        "selftest: PipeWire reports %zu audio device(s).",
        devices.size());
    for (const audio::DeviceInfo& d : devices) {
        auto info = make_device_info(d);
        cordial_logf(CORDIAL_LOG_INFO, "audio",
            "selftest:   id=%d %s%s type=%d productName='%s'",
            info->id, d.is_source ? "input " : "output", d.is_default ? " (host default)" : "",
            info->type, info->productName.c_str());
    }
    cordial_logf(CORDIAL_LOG_INFO, "audio",
        "selftest: capture streams open = %u (must be 0: listing "
        "microphones does not use one).", audio::active_capture_streams());
}


// ------------------------------------------------------------- org.fmod.*

/// FMOD's Java audio path, the one Roblox takes: `org/fmod/FMOD`, `AudioDevice`
/// (`<init>`, `init(IIII)Z`, `write([BI)V`, `close()V`) and `MediaCodec`, with
/// signatures from a JNI trace. `slCreateEngine` is never called on it; the
/// OpenSL ES model is kept for a build that prefers `SL_IID_ENGINE`.

/// `org.fmod.FMOD`
///
/// Three static predicates FMOD consults before choosing an output.
class FMOD : public jnivm::Object {
public:
    /// Whether FMOD's Java side is ready. True: the class is registered and
    /// `AudioDevice` below is real.
    static jboolean checkInit(jnivm::ENV*, jnivm::Class*) { return JNI_TRUE; }

    /// Android's fast-mixer `AudioTrack` flag, which this class does not create.
    /// Claiming it changes FMOD's buffer sizes and produces underruns.
    static jboolean supportsLowLatency(jnivm::ENV*, jnivm::Class*) { return JNI_FALSE; }

    /// **AAudio: true unless `CORDIAL_AUDIO=java` asked otherwise, or there is no
    /// host audio backend.** The same `cordial_audio_backend_is_aaudio` decides
    /// whether `libaaudio.so` is registered, so the two cannot disagree. Answer
    /// false and FMOD never looks for the library.
    ///
    /// **Saying yes is a commitment.** If every `openStream` then fails, FMOD
    /// gives up on audio altogether, with no fallback to `AudioDevice` or OpenSL
    /// ES, hence `host_backend_available()`. See
    /// docs/analysis/aaudio-contract.md and ADR-023.
    static jboolean supportsAAudio(jnivm::ENV*, jnivm::Class*) {
        if (!cordial_audio_backend_is_aaudio()) return JNI_FALSE;
        if (!audio::host_backend_available()) {
            cordial_logf(CORDIAL_LOG_WARN, "audio",
                "AAudio is selected but no PipeWire session is "
                "reachable; answering supportsAAudio() false so FMOD keeps its "
                "AudioDevice fallback. Claiming AAudio here would cost all audio, not just "
                "the low-latency path -- FMOD does not fall back once a stream it opened "
                "through AAudio refuses.");
            return JNI_FALSE;
        }
        return JNI_TRUE;
    }

    static void Register(jnivm::ENV* env) {
        env->GetClass<FMOD>("org/fmod/FMOD");
        auto c = env->GetClass("org/fmod/FMOD");
        c->Hook(env, "checkInit", &FMOD::checkInit);
        c->Hook(env, "supportsLowLatency", &FMOD::supportsLowLatency);
        c->Hook(env, "supportsAAudio", &FMOD::supportsAAudio);
    }
};

/// `org.fmod.AudioDevice`: FMOD's PCM sink, over `PlaybackStream`.
///
/// **`write` must copy.** `PlaybackStream::enqueue` is zero-copy and needs the
/// buffer valid until the drain callback, but the `jbyteArray` pointer is only
/// good for this call.
class AudioDevice : public jnivm::Object {
public:
    /// `init(channels, sampleRate, bufferFrames, numBuffers)`, the order in
    /// Roblox's call `init(2, 48000, 512, 4)`. The magnitude check refuses a
    /// build that passes another order rather than opening a stream at 2 Hz.
    jboolean init(jnivm::ENV* env, jint channels, jint rate, jint buffer_frames, jint buffer_count) {
        cordial_logf(CORDIAL_LOG_DEBUG, "audio",
            "AudioDevice.init(channels=%d, rate=%d, frames=%d, "
            "buffers=%d)", channels, rate, buffer_frames, buffer_count);

        if (rate < 8000 || rate > 192000 || channels < 1 || channels > 8) {
            cordial_logf(CORDIAL_LOG_ERROR, "audio",
                "AudioDevice.init: refusing (channels=%d, rate=%d). "
                "The argument order measured on 2026-08-06 was (channels, rate, frames, "
                "buffers); this build appears to pass something else. Reporting failure rather "
                "than opening a stream at a guessed format.", channels, rate);
            return JNI_FALSE;
        }

        // FMOD's buffer count, which it sized its mixer for: a shallower queue
        // drops what it wrote and a deeper one adds latency.
        //
        // A local first, because the `stream_` calls below must not run under
        // `lock_` (see `close`).
        const uint32_t depth = buffer_count > 0 ? static_cast<uint32_t>(buffer_count) : 4;

        // An `init` over a live stream drops that one and what was queued on it.
        close(env);

        // S16 interleaved, what `write([BI)V` hands over.
        //
        // The sink is `configured_output_device()`, since Roblox has no way to
        // ask for one here (docs/analysis/aaudio-contract.md). Empty means the
        // session's default sink, followed live.
        if (!stream_.open(static_cast<uint32_t>(rate), static_cast<uint32_t>(channels),
                          16, 16, false, depth, audio::configured_output_device())) {
            cordial_logf(CORDIAL_LOG_ERROR, "audio",
                "AudioDevice.init: PipeWire refused a %d Hz, %d "
                "channel S16 stream; reporting failure to FMOD.", rate, channels);
            return JNI_FALSE;
        }
        // Registered before the stream is activated, so there is no window in
        // which PipeWire can process a buffer with no callback to report it.
        stream_.set_drain_callback(&AudioDevice::drained, this);
        stream_.set_active(true);

        // Taken only once the stream is up. `write` and `drained` both gate on
        // `open_`, so publishing it last is what makes them safe rather than
        // merely serialised.
        std::lock_guard<std::mutex> guard(lock_);
        pending_depth_ = depth;
        open_ = true;
        cordial_logf(CORDIAL_LOG_DEBUG, "audio",
            "AudioDevice.init: PipeWire playback open at %d Hz, %d "
            "channel(s), S16.", rate, channels);
        return JNI_TRUE;
    }

    void write(jnivm::ENV* env, std::shared_ptr<jnivm::Array<jbyte>> pcm, jint length) {
        (void)env;
        std::unique_lock<std::mutex> guard(lock_);
        if (!open_ || !pcm || length <= 0) return;
        const jint have = static_cast<jint>(pcm->getSize());
        const jint n = length < have ? length : have;
        auto owned = std::make_unique<uint8_t[]>(static_cast<size_t>(n));
        std::memcpy(owned.get(), pcm->getArray(), static_cast<size_t>(n));
        uint8_t* raw = owned.get();
        // **This blocks, on purpose.** FMOD's mixer uses `AudioTrack.write`
        // blocking as its clock; returning at once would let it spin and drop
        // most buffers. The wait releases the mutex the drain callback takes.
        const auto deadline = std::chrono::steady_clock::now() + std::chrono::milliseconds(500);
        while (!stream_.enqueue(raw, static_cast<uint32_t>(n), raw)) {
            if (space_.wait_until(guard, deadline) == std::cv_status::timeout) {
                // Half a second without the stream taking a buffer is a stalled
                // device, not backpressure. Dropping beats blocking the engine's
                // mixer thread for ever, and it is reported rather than silent.
                static std::atomic<uint64_t> dropped{0};
                const uint64_t n_dropped = ++dropped;
                if ((n_dropped & (n_dropped - 1)) == 0) {
                    cordial_logf(CORDIAL_LOG_WARN, "audio",
                        "AudioDevice.write: no room after 500 ms, "
                        "dropped %llu buffer(s) so far — the playback stream is not draining.",
                        static_cast<unsigned long long>(n_dropped));
                }
                return;
            }
            if (!open_) return;
        }
        owned_.emplace_back(std::move(owned));
    }

    /// **Never call into `stream_` while holding `lock_`.** Every `stream_` entry
    /// point takes PipeWire's thread-loop lock, and that thread calls `drained`,
    /// which takes `lock_`: an AB-BA deadlock that froze the client on leaving a
    /// game. The pump looks healthy through it, so read the engine's threads
    /// before the looper's (docs/analysis/log-startup.md).
    void close(jnivm::ENV*) {
        {
            std::lock_guard<std::mutex> guard(lock_);
            if (!open_) return;
            // Cleared first and under the lock, so a `write` blocked on `space_`
            // wakes and returns, and a second `close` returns here.
            open_ = false;
            space_.notify_all();
        }

        // Deliberately outside the lock. `drained` may be running right now on
        // PipeWire's thread and may take `lock_`; it must be able to finish,
        // because these three calls each wait for that thread.
        stream_.set_active(false);
        stream_.clear();
        stream_.close();

        // Only now, with the stream closed and no further callback possible,
        // is it safe to drop the buffers `drained` erases from. Retaken rather
        // than held across the teardown, which is the entire point.
        {
            std::lock_guard<std::mutex> guard(lock_);
            owned_.clear();
        }
        cordial_logf(CORDIAL_LOG_DEBUG, "audio", "AudioDevice.close: playback stream closed.");
    }

    static void Register(jnivm::ENV* env) {
        env->GetClass<AudioDevice>("org/fmod/AudioDevice");
        auto c = env->GetClass("org/fmod/AudioDevice");
        c->Hook(env, "<init>", [](jnivm::ENV* e, jnivm::Class* cl) {
            return std::make_shared<AudioDevice>(e, cl);
        });
        c->HookInstanceFunction(env, "init", &AudioDevice::init);
        c->HookInstanceFunction(env, "write", &AudioDevice::write);
        c->HookInstanceFunction(env, "close", &AudioDevice::close);
    }

    AudioDevice() = default;
    AudioDevice(jnivm::ENV*, jnivm::Class*) {}

private:
    /// Matches what `PlaybackStream::open` is told, so `enqueue` refuses at the
    /// same depth FMOD's own buffering expects rather than growing without end.
    uint32_t pending_depth_ = 4;

    /// Called from PipeWire's realtime thread, which holds that loop's lock, and
    /// takes ours. **That direction is fixed, so no caller may hold `lock_` and
    /// then enter `stream_`**: see `close`.
    static void drained(void* buffer_context, void* user) {
        auto* self = static_cast<AudioDevice*>(user);
        std::lock_guard<std::mutex> guard(self->lock_);
        for (auto it = self->owned_.begin(); it != self->owned_.end(); ++it) {
            if (it->get() == buffer_context) { self->owned_.erase(it); break; }
        }
        // Wakes a `write` that is waiting for room. Notified with the lock
        // held, which is correct here: the waiter re-checks `enqueue` rather
        // than trusting a flag, so a spurious wake costs one retry.
        self->space_.notify_one();
    }

    std::mutex lock_;
    std::condition_variable space_;
    bool open_ = false;
    cordial::audio::PlaybackStream stream_;
    std::vector<std::unique_ptr<uint8_t[]>> owned_;
};

void register_audio_classes(jnivm::ENV* env) {
    CharSequence::Register(env);
    AudioDeviceInfo::Register(env);
    AudioManager::Register(env);
    AudioRecord::Register(env);
    WebRtcAudioManager::Register(env);
    WebRtcAudioRecord::Register(env);
    WebRtcAudioTrack::Register(env);
    FMOD::Register(env);
    AudioDevice::Register(env);
    audio_selftest();
}

} // namespace cordial
