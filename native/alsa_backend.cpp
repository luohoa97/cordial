// ALSA, a host backend (ADR-023). **ALSA hands over nothing**, only a device
// whose write blocks when full, so this backend owns a writer thread, the only
// thing that touches the device once open. Three rules:
//
// Report what was granted, not asked: the `_near` setters change the value and
// the engine reads it back (docs/analysis/aaudio-contract.md). The burst is the
// real period size, since FMOD sizes itself from `getFramesPerBurst`. **No mutex
// on `snd_pcm_t*`**: `close` stops the writer with an atomic, joins, then frees;
// a shared mutex is an AB-BA deadlock.
//
// An empty `CORDIAL_AUDIO_SINK` does not follow the default sink here: ALSA
// resolves `default` once. A PipeWire `node.name` is not a PCM name either.

#include "pipewire_backend.h"
#include "cordial_log.h"

#include <atomic>
#include <cstdio>
#include <cstring>
#include <memory>
#include <system_error>
#include <thread>
#include <vector>

#ifdef CORDIAL_HAVE_ALSA

#include <alsa/asoundlib.h>
#include <dlfcn.h>

namespace cordial::audio {
namespace {

/// Everything this file calls in `libasound`, resolved once. Spelled out, so a
/// missing symbol names itself.
struct Alsa {
    int (*open)(snd_pcm_t**, const char*, snd_pcm_stream_t, int);
    int (*close)(snd_pcm_t*);
    int (*prepare)(snd_pcm_t*);
    int (*drop)(snd_pcm_t*);
    snd_pcm_sframes_t (*writei)(snd_pcm_t*, const void*, snd_pcm_uframes_t);
    int (*recover)(snd_pcm_t*, int, int);

    int (*hw_params_malloc)(snd_pcm_hw_params_t**);
    void (*hw_params_free)(snd_pcm_hw_params_t*);
    int (*hw_params_any)(snd_pcm_t*, snd_pcm_hw_params_t*);
    int (*hw_params_set_access)(snd_pcm_t*, snd_pcm_hw_params_t*, snd_pcm_access_t);
    int (*hw_params_set_format)(snd_pcm_t*, snd_pcm_hw_params_t*, snd_pcm_format_t);
    int (*hw_params_set_rate_near)(snd_pcm_t*, snd_pcm_hw_params_t*, unsigned int*, int*);
    int (*hw_params_set_channels_near)(snd_pcm_t*, snd_pcm_hw_params_t*, unsigned int*);
    int (*hw_params_set_period_size_near)(snd_pcm_t*, snd_pcm_hw_params_t*,
                                          snd_pcm_uframes_t*, int*);
    int (*hw_params_set_buffer_size_near)(snd_pcm_t*, snd_pcm_hw_params_t*, snd_pcm_uframes_t*);
    int (*hw_params)(snd_pcm_t*, snd_pcm_hw_params_t*);
    int (*hw_params_get_rate)(const snd_pcm_hw_params_t*, unsigned int*, int*);
    int (*hw_params_get_channels)(const snd_pcm_hw_params_t*, unsigned int*);
    int (*hw_params_get_period_size)(const snd_pcm_hw_params_t*, snd_pcm_uframes_t*, int*);
    const char* (*strerror)(int);
};

const Alsa* alsa() {
    static const Alsa* table = [] () -> const Alsa* {
        void* lib = ::dlopen("libasound.so.2", RTLD_LAZY | RTLD_LOCAL);
        if (!lib) {
            cordial_logf(CORDIAL_LOG_INFO, "audio",
                "libasound.so.2 is not on this machine; the ALSA "
                "backend is unavailable.");
            return nullptr;
        }
        auto* t = new Alsa{};
        bool ok = true;
        auto need = [&] (auto& slot, const char* name) {
            void* sym = ::dlsym(lib, name);
            if (!sym) {
                cordial_logf(CORDIAL_LOG_ERROR, "audio",
                    "libasound.so.2 has no %s; refusing to use a "
                    "half-resolved backend.", name);
                ok = false;
                return;
            }
            slot = reinterpret_cast<std::remove_reference_t<decltype(slot)>>(sym);
        };
#define NEED(field, name) need(t->field, name)
        NEED(open, "snd_pcm_open");
        NEED(close, "snd_pcm_close");
        NEED(prepare, "snd_pcm_prepare");
        NEED(drop, "snd_pcm_drop");
        NEED(writei, "snd_pcm_writei");
        NEED(recover, "snd_pcm_recover");
        NEED(hw_params_malloc, "snd_pcm_hw_params_malloc");
        NEED(hw_params_free, "snd_pcm_hw_params_free");
        NEED(hw_params_any, "snd_pcm_hw_params_any");
        NEED(hw_params_set_access, "snd_pcm_hw_params_set_access");
        NEED(hw_params_set_format, "snd_pcm_hw_params_set_format");
        NEED(hw_params_set_rate_near, "snd_pcm_hw_params_set_rate_near");
        NEED(hw_params_set_channels_near, "snd_pcm_hw_params_set_channels_near");
        NEED(hw_params_set_period_size_near, "snd_pcm_hw_params_set_period_size_near");
        NEED(hw_params_set_buffer_size_near, "snd_pcm_hw_params_set_buffer_size_near");
        NEED(hw_params, "snd_pcm_hw_params");
        NEED(hw_params_get_rate, "snd_pcm_hw_params_get_rate");
        NEED(hw_params_get_channels, "snd_pcm_hw_params_get_channels");
        NEED(hw_params_get_period_size, "snd_pcm_hw_params_get_period_size");
        NEED(strerror, "snd_strerror");
#undef NEED
        if (!ok) { delete t; return nullptr; }
        return t;
    }();
    return table;
}

class AlsaStream final : public OutputStream {
public:
    AlsaStream() = default;
    ~AlsaStream() override { close(); }

    bool open(uint32_t sample_bits, bool is_float, const char* node_description,
              const char* target_node_name, FillCallback cb, void* user) override;
    void close() override;
    bool is_open() const override { return pcm_ != nullptr; }

    void set_running(bool running) override { running_.store(running, std::memory_order_relaxed); }
    bool is_running() const override { return running_.load(std::memory_order_relaxed); }

    uint32_t rate_hz() const override { return rate_; }
    uint32_t channels() const override { return channels_; }
    uint32_t sample_bits() const override { return 32; }
    bool sample_is_float() const override { return true; }
    uint32_t burst_frames() const override { return period_; }
    uint64_t silence_cycles() const override { return silence_.load(std::memory_order_relaxed); }

private:
    void writer();

    snd_pcm_t* pcm_ = nullptr;
    std::thread thread_;
    std::vector<float> buffer_;

    FillCallback fill_ = nullptr;
    void* user_ = nullptr;
    uint32_t rate_ = 0;
    uint32_t channels_ = 0;
    uint32_t period_ = 0;

    std::atomic<bool> quit_{false};
    std::atomic<bool> running_{false};
    std::atomic<uint64_t> silence_{0};
};

/// The whole backend, on one thread that owns the device.
///
/// `snd_pcm_writei` blocking on a full device *is* the pacing. The realtime rule
/// from `pipewire_backend.h` applies to everything reached from `fill_`: no
/// lock, allocation or logging, hence the buffer sized once in `open`.
void AlsaStream::writer() {
    const Alsa* a = alsa();
    while (!quit_.load(std::memory_order_relaxed)) {
        const uint32_t frames = period_;
        if (running_.load(std::memory_order_relaxed) && fill_) {
            if (!fill_(buffer_.data(), frames, user_)) {
                // The engine asked to stop being pulled. Silence, not teardown:
                // this may be inside its own callback, where teardown deadlocks.
                running_.store(false, std::memory_order_relaxed);
            }
        } else {
            std::memset(buffer_.data(), 0, buffer_.size() * sizeof(float));
            silence_.fetch_add(1, std::memory_order_relaxed);
        }
        // A signal can end a write early, so what is left goes in another.
        for (uint32_t done = 0; done < frames;) {
            snd_pcm_sframes_t wrote =
                a->writei(pcm_, buffer_.data() + static_cast<size_t>(done) * channels_, frames - done);
            if (wrote > 0) {
                done += static_cast<uint32_t>(wrote);
                continue;
            }
            if (wrote == 0) break;
            // **Recover rather than give up**: an underrun is ordinary.
            // `snd_pcm_recover` handles EPIPE and ESTRPIPE and returns anything
            // else untouched. The rest of this period is late, so it is dropped.
            int err = a->recover(pcm_, static_cast<int>(wrote), 1 /* silent */);
            if (err < 0) {
                cordial_logf(CORDIAL_LOG_ERROR, "audio",
                    "write failed and could not recover: %s; the "
                    "stream is stopping.", a->strerror(err));
                return;
            }
            break;
        }
    }
}

bool AlsaStream::open(uint32_t, bool, const char*, const char* target_node_name,
                      FillCallback cb, void* user) {
    const Alsa* a = alsa();
    if (!a) return false;
    close();

    fill_ = cb;
    user_ = user;

    // A PCM name, not a PipeWire node name (see the header). `default` is
    // alsa-lib's own configured default, which on a machine running PipeWire is
    // usually its ALSA plugin, and on one that is not is the hardware.
    const char* device = (target_node_name && target_node_name[0]) ? target_node_name : "default";
    // Its name stays out of the log, which goes into log reports (ADR-101).
    const char* named = (target_node_name && target_node_name[0]) ? "the chosen" : "the default";
    int err = a->open(&pcm_, device, SND_PCM_STREAM_PLAYBACK, 0);
    if (err < 0) {
        cordial_logf(CORDIAL_LOG_INFO, "audio",
            "could not open %s PCM: %s; this backend is "
            "unavailable for this run.", named, a->strerror(err));
        pcm_ = nullptr;
        return false;
    }

    snd_pcm_hw_params_t* params = nullptr;
    if (a->hw_params_malloc(&params) < 0) { close(); return false; }

    // Asked for, then read back. **Every `_near` call may change the value it
    // is given**, and what the engine is told has to be what the device
    // granted, not what this file would have preferred.
    unsigned int rate = 48000;
    unsigned int channels = 2;
    snd_pcm_uframes_t period = 1024;
    snd_pcm_uframes_t buffer_frames = period * 4;
    bool ok = a->hw_params_any(pcm_, params) >= 0
        && a->hw_params_set_access(pcm_, params, SND_PCM_ACCESS_RW_INTERLEAVED) >= 0
        && a->hw_params_set_format(pcm_, params, SND_PCM_FORMAT_FLOAT_LE) >= 0
        && a->hw_params_set_rate_near(pcm_, params, &rate, nullptr) >= 0
        && a->hw_params_set_channels_near(pcm_, params, &channels) >= 0
        && a->hw_params_set_period_size_near(pcm_, params, &period, nullptr) >= 0
        && a->hw_params_set_buffer_size_near(pcm_, params, &buffer_frames) >= 0
        && a->hw_params(pcm_, params) >= 0;

    if (ok) {
        unsigned int got_rate = 0, got_channels = 0;
        snd_pcm_uframes_t got_period = 0;
        a->hw_params_get_rate(params, &got_rate, nullptr);
        a->hw_params_get_channels(params, &got_channels);
        a->hw_params_get_period_size(params, &got_period, nullptr);
        rate_ = got_rate;
        channels_ = got_channels;
        period_ = static_cast<uint32_t>(got_period);
    }
    a->hw_params_free(params);

    if (!ok || rate_ == 0 || channels_ == 0 || period_ == 0) {
        cordial_logf(CORDIAL_LOG_ERROR, "audio",
            "%s PCM takes float32 interleaved at no rate "
            "this backend can offer.", named);
        close();
        return false;
    }

    if (a->prepare(pcm_) < 0) { close(); return false; }

    // Sized once, here, because the writer may not allocate.
    buffer_.assign(static_cast<size_t>(period_) * channels_, 0.0f);
    quit_.store(false, std::memory_order_relaxed);
    try {
        thread_ = std::thread([this] { writer(); });
    } catch (const std::system_error& e) {
        cordial_logf(CORDIAL_LOG_ERROR, "audio", "could not start the ALSA writer: %s", e.what());
        close();
        return false;
    }

    cordial_logf(CORDIAL_LOG_INFO, "audio",
        "opened %u Hz, %u channel(s), PCM_FLOAT, %u frames per "
        "period, on %s PCM. Rate and channels are what the device granted, not what was "
        "asked for.", rate_, channels_, period_, named);
    return true;
}

void AlsaStream::close() {
    const Alsa* a = alsa();
    running_.store(false, std::memory_order_relaxed);
    quit_.store(true, std::memory_order_relaxed);
    if (thread_.joinable()) {
        // **Joined before anything is freed, and nothing is held while
        // joining.** The writer owns `pcm_` for its whole life; a lock shared
        // between it and this function is the AB-BA deadlock the header names.
        thread_.join();
    }
    if (pcm_ && a) {
        a->drop(pcm_);
        a->close(pcm_);
    }
    pcm_ = nullptr;
    buffer_.clear();
    buffer_.shrink_to_fit();
    fill_ = nullptr;
    user_ = nullptr;
}

} // namespace

bool alsa_available() {
    // Only opening a PCM proves a device is there, and `supportsAAudio()` is a
    // one-way door (ADR-023). It can fail transiently, hence cached.
    static const bool ok = [] {
        const Alsa* a = alsa();
        if (!a) return false;
        snd_pcm_t* pcm = nullptr;
        if (a->open(&pcm, "default", SND_PCM_STREAM_PLAYBACK, 0) < 0) return false;
        a->close(pcm);
        return true;
    }();
    return ok;
}

std::unique_ptr<OutputStream> make_alsa_stream() { return std::make_unique<AlsaStream>(); }

} // namespace cordial::audio

#else // !CORDIAL_HAVE_ALSA

namespace cordial::audio {

// Built without alsa-lib-devel. Honest rather than absent, so the selector can
// tell a run that asked for ALSA that it did not get it.
bool alsa_available() { return false; }
std::unique_ptr<OutputStream> make_alsa_stream() { return nullptr; }

} // namespace cordial::audio

#endif // CORDIAL_HAVE_ALSA
