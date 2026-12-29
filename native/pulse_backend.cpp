// PulseAudio, a second host backend (ADR-023), for machines running real
// `pulseaudio` or without `pipewire-pulse`.
//
// The engine sets no rate or channel count and reads them back, and FMOD sizes
// itself from `getFramesPerBurst`, so `rate_hz`, `channels` and `burst_frames`
// must be what the server gave (docs/analysis/aaudio-contract.md).
//
// Rules, from `pipewire_backend.h`. **The fill path may not lock, allocate,
// free, log or make a syscall**: the engine's callback runs on PulseAudio's
// mainloop thread, inside its lock. **`set_running(false)` writes silence rather
// than corking**, which would take that lock and deadlock if called from the
// callback. **Never hold a mutex of this file's across a `pa_*` call** (AB-BA);
// every field the mainloop touches is set before connecting or is atomic.
//
// `libpulse.so.0` is `dlsym`'d, so a machine without it only loses this backend.
// Without the headers this compiles to one that reports itself unavailable.

#include "pipewire_backend.h"
#include "cordial_log.h"

#include <atomic>
#include <cstdio>
#include <cstring>
#include <memory>
#include <string>

#ifdef CORDIAL_HAVE_PULSE

#include <dlfcn.h>
#include <pulse/pulseaudio.h>
#include <sys/time.h>

namespace cordial::audio {
namespace {

/// Everything this file calls in `libpulse`, resolved once. Spelled out, so a
/// missing symbol names itself in the log.
struct Pulse {
    pa_threaded_mainloop* (*mainloop_new)();
    void (*mainloop_free)(pa_threaded_mainloop*);
    int (*mainloop_start)(pa_threaded_mainloop*);
    void (*mainloop_stop)(pa_threaded_mainloop*);
    void (*mainloop_lock)(pa_threaded_mainloop*);
    void (*mainloop_unlock)(pa_threaded_mainloop*);
    void (*mainloop_wait)(pa_threaded_mainloop*);
    void (*mainloop_signal)(pa_threaded_mainloop*, int);
    pa_mainloop_api* (*mainloop_get_api)(pa_threaded_mainloop*);

    pa_context* (*context_new)(pa_mainloop_api*, const char*);
    void (*context_unref)(pa_context*);
    int (*context_connect)(pa_context*, const char*, pa_context_flags_t, const pa_spawn_api*);
    void (*context_disconnect)(pa_context*);
    pa_context_state_t (*context_get_state)(pa_context*);
    void (*context_set_state_callback)(pa_context*, pa_context_notify_cb_t, void*);

    pa_stream* (*stream_new)(pa_context*, const char*, const pa_sample_spec*, const pa_channel_map*);
    void (*stream_unref)(pa_stream*);
    int (*stream_connect_playback)(pa_stream*, const char*, const pa_buffer_attr*,
                                   pa_stream_flags_t, const pa_cvolume*, pa_stream*);
    int (*stream_disconnect)(pa_stream*);
    pa_stream_state_t (*stream_get_state)(pa_stream*);
    void (*stream_set_state_callback)(pa_stream*, pa_stream_notify_cb_t, void*);
    void (*stream_set_write_callback)(pa_stream*, pa_stream_request_cb_t, void*);
    int (*stream_begin_write)(pa_stream*, void**, size_t*);
    int (*stream_cancel_write)(pa_stream*);
    int (*stream_write)(pa_stream*, const void*, size_t, pa_free_cb_t, int64_t, pa_seek_mode_t);
    const pa_sample_spec* (*stream_get_sample_spec)(pa_stream*);
    const pa_buffer_attr* (*stream_get_buffer_attr)(pa_stream*);
};

const Pulse* pulse() {
    static const Pulse* table = [] () -> const Pulse* {
        void* lib = ::dlopen("libpulse.so.0", RTLD_LAZY | RTLD_LOCAL);
        if (!lib) {
            cordial_logf(CORDIAL_LOG_INFO, "audio",
                "libpulse.so.0 is not on this machine; the PulseAudio "
                "backend is unavailable.");
            return nullptr;
        }
        auto* t = new Pulse{};
        bool ok = true;
        auto need = [&] (auto& slot, const char* name) {
            void* sym = ::dlsym(lib, name);
            if (!sym) {
                cordial_logf(CORDIAL_LOG_ERROR, "audio",
                    "libpulse.so.0 has no %s; refusing to use a "
                    "half-resolved backend.", name);
                ok = false;
                return;
            }
            slot = reinterpret_cast<std::remove_reference_t<decltype(slot)>>(sym);
        };
#define NEED(field, name) need(t->field, name)
        NEED(mainloop_new, "pa_threaded_mainloop_new");
        NEED(mainloop_free, "pa_threaded_mainloop_free");
        NEED(mainloop_start, "pa_threaded_mainloop_start");
        NEED(mainloop_stop, "pa_threaded_mainloop_stop");
        NEED(mainloop_lock, "pa_threaded_mainloop_lock");
        NEED(mainloop_unlock, "pa_threaded_mainloop_unlock");
        NEED(mainloop_wait, "pa_threaded_mainloop_wait");
        NEED(mainloop_signal, "pa_threaded_mainloop_signal");
        NEED(mainloop_get_api, "pa_threaded_mainloop_get_api");
        NEED(context_new, "pa_context_new");
        NEED(context_unref, "pa_context_unref");
        NEED(context_connect, "pa_context_connect");
        NEED(context_disconnect, "pa_context_disconnect");
        NEED(context_get_state, "pa_context_get_state");
        NEED(context_set_state_callback, "pa_context_set_state_callback");
        NEED(stream_new, "pa_stream_new");
        NEED(stream_unref, "pa_stream_unref");
        NEED(stream_connect_playback, "pa_stream_connect_playback");
        NEED(stream_disconnect, "pa_stream_disconnect");
        NEED(stream_get_state, "pa_stream_get_state");
        NEED(stream_set_state_callback, "pa_stream_set_state_callback");
        NEED(stream_set_write_callback, "pa_stream_set_write_callback");
        NEED(stream_begin_write, "pa_stream_begin_write");
        NEED(stream_cancel_write, "pa_stream_cancel_write");
        NEED(stream_write, "pa_stream_write");
        NEED(stream_get_sample_spec, "pa_stream_get_sample_spec");
        NEED(stream_get_buffer_attr, "pa_stream_get_buffer_attr");
#undef NEED
        if (!ok) { delete t; return nullptr; }
        return t;
    }();
    return table;
}

} // namespace

namespace {

/// One playback stream on a PulseAudio server. As `CallbackStream`, it holds
/// nothing before `open()` or after `close()`.
class PulseStream final : public OutputStream {
public:
    PulseStream() = default;
    ~PulseStream() override { close(); }

    bool open(uint32_t sample_bits, bool is_float, const char* node_description,
              const char* target_node_name, FillCallback cb, void* user) override;
    void close() override;
    // Not `stream_`, which the mainloop thread replaces after a server restart.
    bool is_open() const override { return open_.load(); }

    void set_running(bool running) override { running_.store(running, std::memory_order_relaxed); }
    bool is_running() const override { return running_.load(std::memory_order_relaxed); }

    uint32_t rate_hz() const override { return rate_; }
    uint32_t channels() const override { return channels_; }
    uint32_t sample_bits() const override { return 32; }
    bool sample_is_float() const override { return true; }
    uint32_t burst_frames() const override { return burst_.load(std::memory_order_relaxed); }
    uint64_t silence_cycles() const override { return silence_.load(std::memory_order_relaxed); }

private:
    static void on_context_state(pa_context*, void* self);
    static void on_stream_state(pa_stream*, void* self);
    static void on_write(pa_stream*, size_t bytes, void* self);
    static void on_retry(pa_mainloop_api*, pa_time_event*, const timeval*, void* self);
    static void on_discard(pa_mainloop_api*, pa_time_event*, const timeval*, void* self);

    // The first three need the mainloop locked, which its own callbacks have.
    bool connect_context();
    bool connect_stream();
    void drop_connection();
    void retry_later();

    pa_threaded_mainloop* loop_ = nullptr;
    pa_context* context_ = nullptr;
    pa_stream* stream_ = nullptr;
    /// Armed while the server is away and no attempt is in flight.
    pa_time_event* retry_ = nullptr;
    /// Mainloop thread only, and only so that an outage is logged once.
    bool lost_ = false;
    /// From the server going away until the next one asks for audio, with the
    /// timer that takes it meanwhile. Mainloop thread only.
    bool away_ = false;
    pa_time_event* discard_ = nullptr;
    Discard nowhere_;
    /// Set once `open` has succeeded: from then on a failure is retried.
    std::atomic<bool> open_{false};
    /// Kept to connect a second time.
    std::string description_;
    std::string sink_;

    FillCallback fill_ = nullptr;
    void* user_ = nullptr;
    uint32_t rate_ = 0;
    uint32_t channels_ = 0;
    /// Set once, before the stream connects, so the callback thread reads it
    /// without synchronising. Everything else it touches is atomic.
    uint32_t frame_bytes_ = 0;

    std::atomic<uint32_t> burst_{0};
    std::atomic<uint64_t> silence_{0};
    std::atomic<bool> running_{false};
};

void PulseStream::on_context_state(pa_context* context, void* self) {
    auto* s = static_cast<PulseStream*>(self);
    const Pulse* pa = pulse();
    if (s->open_.load()) {
        const pa_context_state_t st = pa->context_get_state(context);
        if (st == PA_CONTEXT_READY) {
            if (!s->connect_stream()) s->retry_later();
        } else if (!PA_CONTEXT_IS_GOOD(st)) {
            s->retry_later();
        }
    }
    pa->mainloop_signal(s->loop_, 0);
}

void PulseStream::on_stream_state(pa_stream* stream, void* self) {
    auto* s = static_cast<PulseStream*>(self);
    const Pulse* pa = pulse();
    if (s->open_.load()) {
        const pa_stream_state_t st = pa->stream_get_state(stream);
        if (st == PA_STREAM_READY) {
            s->lost_ = false;
            cordial_logf(CORDIAL_LOG_INFO, "audio", "PulseAudio is back; stream reconnected.");
        } else if (!PA_STREAM_IS_GOOD(st)) {
            s->retry_later();
        }
    }
    pa->mainloop_signal(s->loop_, 0);
}

/// One attempt a second, on the mainloop thread, for as long as it takes. A
/// server that was restarted or has gone takes the context with it, so the
/// whole connection is made again rather than the stream alone.
void PulseStream::retry_later() {
    if (retry_) return;
    if (!lost_) {
        lost_ = true;
        cordial_logf(CORDIAL_LOG_WARN, "audio",
            "lost the connection to PulseAudio; no sound until it is back. "
            "Asking for it once a second.");
    }
    timeval when;
    gettimeofday(&when, nullptr);
    pa_mainloop_api* api = pulse()->mainloop_get_api(loop_);
    away_ = true;
    if (!discard_) discard_ = api->time_new(api, &when, &PulseStream::on_discard, this);
    ++when.tv_sec;
    retry_ = api->time_new(api, &when, &PulseStream::on_retry, this);
}

void PulseStream::on_retry(pa_mainloop_api* api, pa_time_event* event, const timeval*,
                           void* self) {
    auto* s = static_cast<PulseStream*>(self);
    api->time_free(event);
    s->retry_ = nullptr;
    s->drop_connection();
    if (!s->connect_context()) s->retry_later();
}

void PulseStream::on_discard(pa_mainloop_api* api, pa_time_event* event, const timeval*,
                             void* self) {
    auto* s = static_cast<PulseStream*>(self);
    if (!s->away_) {
        api->time_free(event);
        s->discard_ = nullptr;
        return;
    }
    if (s->running_.load(std::memory_order_relaxed) &&
        !s->nowhere_.tick(s->rate_, s->burst_.load(std::memory_order_relaxed), s->frame_bytes_,
                          s->fill_, s->user_)) {
        s->running_.store(false, std::memory_order_relaxed);
    }
    // From now and not from when this was due, or waking from sleep would be
    // followed by every tick missed meanwhile.
    timeval next;
    gettimeofday(&next, nullptr);
    next.tv_usec += Discard::kTickMs * 1000;
    if (next.tv_usec >= 1'000'000) {
        ++next.tv_sec;
        next.tv_usec -= 1'000'000;
    }
    api->time_restart(event, &next);
}

void PulseStream::drop_connection() {
    const Pulse* pa = pulse();
    if (stream_) {
        pa->stream_set_state_callback(stream_, nullptr, nullptr);
        pa->stream_set_write_callback(stream_, nullptr, nullptr);
        pa->stream_disconnect(stream_);
        pa->stream_unref(stream_);
        stream_ = nullptr;
    }
    if (context_) {
        pa->context_set_state_callback(context_, nullptr, nullptr);
        pa->context_disconnect(context_);
        pa->context_unref(context_);
        context_ = nullptr;
    }
}

bool PulseStream::connect_context() {
    const Pulse* pa = pulse();
    context_ = pa->context_new(pa->mainloop_get_api(loop_), description_.c_str());
    if (!context_) return false;
    pa->context_set_state_callback(context_, &PulseStream::on_context_state, this);
    return pa->context_connect(context_, nullptr, PA_CONTEXT_NOAUTOSPAWN, nullptr) >= 0;
}

bool PulseStream::connect_stream() {
    const Pulse* pa = pulse();
    const pa_sample_spec spec{PA_SAMPLE_FLOAT32LE, rate_, static_cast<uint8_t>(channels_)};
    stream_ = pa->stream_new(context_, "Roblox", &spec, nullptr);
    if (!stream_) return false;
    pa->stream_set_state_callback(stream_, &PulseStream::on_stream_state, this);
    pa->stream_set_write_callback(stream_, &PulseStream::on_write, this);

    // Null means the server's default, followed when it changes, which is what
    // `CORDIAL_AUDIO_SINK` unset means.
    const char* sink = sink_.empty() ? nullptr : sink_.c_str();
    // With no buffer attributes the server targets about two seconds
    // (<pulse/def.h>) and every sound is late: a tone took 0.3 s on
    // `pipewire-pulse`, 0.1 s with these. `PULSE_LATENCY_MSEC` overrides.
    pa_buffer_attr want{};
    want.maxlength = want.prebuf = want.fragsize = static_cast<uint32_t>(-1);
    const uint32_t frames = output_latency_frames();
    want.minreq = (frames ? frames : 1024) * frame_bytes_;
    want.tlength = 3 * want.minreq;
    return pa->stream_connect_playback(stream_, sink, &want, PA_STREAM_ADJUST_LATENCY, nullptr,
                                       nullptr) >= 0;
}

/// PulseAudio saying "there is room for `bytes`". **Runs on the mainloop thread
/// with its lock held**, so the realtime rule covers everything reached from
/// here, the engine's callback included.
void PulseStream::on_write(pa_stream* stream, size_t bytes, void* self) {
    auto* s = static_cast<PulseStream*>(self);
    const Pulse* pa = pulse();
    if (!pa || s->frame_bytes_ == 0) return;
    s->away_ = false;

    // The server's own idea of how much it wants, which is the only truthful
    // answer to `getFramesPerBurst` -- and FMOD multiplies it by nine to size
    // itself, so a guess here is a buffer nine times the wrong size.
    s->burst_.store(static_cast<uint32_t>(bytes / s->frame_bytes_), std::memory_order_relaxed);

    while (bytes > 0) {
        void* dst = nullptr;
        size_t chunk = bytes;
        if (pa->stream_begin_write(stream, &dst, &chunk) < 0 || !dst || chunk == 0) return;
        const uint32_t frames = static_cast<uint32_t>(chunk / s->frame_bytes_);
        if (frames == 0) {
            pa->stream_cancel_write(stream);
            return;
        }
        // **Silence rather than a cork when stopped**, so `set_running` stays
        // callable from inside this callback; see rule 2 at the top.
        bool keep = true;
        if (s->running_.load(std::memory_order_relaxed) && s->fill_) {
            keep = s->fill_(dst, frames, s->user_);
        } else {
            std::memset(dst, 0, static_cast<size_t>(frames) * s->frame_bytes_);
            s->silence_.fetch_add(1, std::memory_order_relaxed);
        }
        pa->stream_write(stream, dst, static_cast<size_t>(frames) * s->frame_bytes_, nullptr, 0,
                         PA_SEEK_RELATIVE);
        if (!keep) {
            // The engine asked to stop being pulled. Silence from here rather
            // than a disconnect, for the same reason `set_running` does.
            s->running_.store(false, std::memory_order_relaxed);
            return;
        }
        bytes -= static_cast<size_t>(frames) * s->frame_bytes_;
    }
}

bool PulseStream::open(uint32_t, bool, const char* node_description,
                       const char* target_node_name, FillCallback cb, void* user) {
    const Pulse* pa = pulse();
    if (!pa) return false;
    close();

    fill_ = cb;
    user_ = user;

    // PulseAudio needs a concrete spec, and `pa_stream_get_sample_spec` returns
    // what was *asked for*, so unlike PipeWire this is a choice, not a
    // measurement. 48 kHz stereo float is what PipeWire negotiates here.
    pa_sample_spec spec{};
    spec.format = PA_SAMPLE_FLOAT32LE;
    spec.rate = 48000;
    spec.channels = 2;
    rate_ = spec.rate;
    channels_ = spec.channels;
    frame_bytes_ = sizeof(float) * spec.channels;

    description_ = node_description ? node_description : "Cordial";
    sink_ = target_node_name ? target_node_name : "";

    loop_ = pa->mainloop_new();
    if (!loop_) return false;

    pa->mainloop_lock(loop_);
    if (pa->mainloop_start(loop_) < 0 || !connect_context()) {
        pa->mainloop_unlock(loop_);
        close();
        return false;
    }
    for (;;) {
        pa_context_state_t st = pa->context_get_state(context_);
        if (st == PA_CONTEXT_READY) break;
        if (st == PA_CONTEXT_FAILED || st == PA_CONTEXT_TERMINATED) {
            pa->mainloop_unlock(loop_);
            cordial_logf(CORDIAL_LOG_INFO, "audio",
                "no PulseAudio server answered; this backend is "
                "unavailable for this run.");
            close();
            return false;
        }
        pa->mainloop_wait(loop_);
    }

    if (!connect_stream()) {
        pa->mainloop_unlock(loop_);
        close();
        return false;
    }
    for (;;) {
        pa_stream_state_t st = pa->stream_get_state(stream_);
        if (st == PA_STREAM_READY) break;
        if (st == PA_STREAM_FAILED || st == PA_STREAM_TERMINATED) {
            pa->mainloop_unlock(loop_);
            close();
            return false;
        }
        pa->mainloop_wait(loop_);
    }

    // Seed the burst from the server's own attributes so the first
    // `getFramesPerBurst` is a real number rather than zero; `on_write`
    // replaces it with what was actually asked for on every cycle.
    if (const pa_buffer_attr* attr = pa->stream_get_buffer_attr(stream_)) {
        if (attr->minreq != static_cast<uint32_t>(-1) && frame_bytes_ != 0) {
            burst_.store(attr->minreq / frame_bytes_, std::memory_order_relaxed);
        }
    }
    open_.store(true);
    pa->mainloop_unlock(loop_);

    cordial_logf(CORDIAL_LOG_INFO, "audio",
        "opened %u Hz, %u channel(s), PCM_FLOAT, %u frames per burst, "
        "on %s.", rate_, channels_, burst_.load(std::memory_order_relaxed),
        sink_.empty() ? "the server's default sink" : sink_.c_str());
    return true;
}

void PulseStream::close() {
    const Pulse* pa = pulse();
    if (!pa) return;
    running_.store(false, std::memory_order_relaxed);
    // Before anything is disconnected, so that no callback arranges a retry.
    open_.store(false);
    if (loop_) pa->mainloop_stop(loop_);
    drop_connection();
    if (loop_) {
        // Frees the pending timers with it.
        pa->mainloop_free(loop_);
        loop_ = nullptr;
        retry_ = nullptr;
        discard_ = nullptr;
    }
    lost_ = false;
    away_ = false;
    fill_ = nullptr;
    user_ = nullptr;
}

} // namespace

bool pulse_available() {
    // **Prove a server is there by connecting**: `supportsAAudio()` is a one-way
    // door, and a backend that says yes and cannot open leaves the session
    // silent (ADR-023).
    static const bool ok = [] {
        const Pulse* pa = pulse();
        if (!pa) return false;
        pa_threaded_mainloop* loop = pa->mainloop_new();
        if (!loop) return false;
        bool ready = false;
        pa_context* ctx = pa->context_new(pa->mainloop_get_api(loop), "Cordial (probe)");
        if (ctx) {
            struct Probe { pa_threaded_mainloop* loop; } probe{loop};
            pa->context_set_state_callback(ctx, [] (pa_context*, void* p) {
                pulse()->mainloop_signal(static_cast<Probe*>(p)->loop, 0);
            }, &probe);
            pa->mainloop_lock(loop);
            if (pa->mainloop_start(loop) >= 0 &&
                pa->context_connect(ctx, nullptr, PA_CONTEXT_NOAUTOSPAWN, nullptr) >= 0) {
                for (;;) {
                    pa_context_state_t st = pa->context_get_state(ctx);
                    if (st == PA_CONTEXT_READY) { ready = true; break; }
                    if (st == PA_CONTEXT_FAILED || st == PA_CONTEXT_TERMINATED) break;
                    pa->mainloop_wait(loop);
                }
            }
            pa->mainloop_unlock(loop);
            pa->mainloop_stop(loop);
            pa->context_disconnect(ctx);
            pa->context_unref(ctx);
        }
        pa->mainloop_free(loop);
        return ready;
    }();
    return ok;
}

std::unique_ptr<OutputStream> make_pulse_stream() { return std::make_unique<PulseStream>(); }

} // namespace cordial::audio

#else // !CORDIAL_HAVE_PULSE

namespace cordial::audio {

// Built without pulseaudio-libs-devel. Honest rather than absent: the selector
// asks `pulse_available()` and gets a truthful no, so a run that asked for this
// backend is told it did not get one instead of going silent.
bool pulse_available() { return false; }
std::unique_ptr<OutputStream> make_pulse_stream() { return nullptr; }

} // namespace cordial::audio

#endif // CORDIAL_HAVE_PULSE
