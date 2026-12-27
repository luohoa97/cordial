// Does the ALSA backend open, get pulled and produce sound? Standalone, because
// the engine does not open audio on every launch.
//
// **`default` is not hardware**: under PipeWire it is PipeWire's ALSA plugin.
// For a real device use `hw:0,0`, after taking the card from the session
// (ADR-023).
//
// It plays a quiet 440 Hz tone. `getXRunCount` reads zero even when underrunning
// every cycle; a frame count climbing at the sample rate is the evidence.
//
// Build and run by hand; needs a live PulseAudio server (`pipewire-pulse` will
// do):
//
//     clang++ -std=c++20 -O1 -DCORDIAL_HAVE_ALSA=1 -I native \
//       native/alsa_backend_probe.cpp native/alsa_backend.cpp -ldl -lpthread -o /tmp/alsa-probe
#include "cordial_log_probe.h"
#include "pipewire_backend.h"
#include <cmath>
#include <cstdio>
#include <thread>
#include <chrono>
#include <atomic>

static std::atomic<uint64_t> g_frames{0};
static double g_phase = 0.0;
// What the device granted, which need not be the two asked for.
static uint32_t g_channels = 0;

static bool fill(void* dst, uint32_t frames, void*) {
    float* out = static_cast<float*>(dst);
    for (uint32_t i = 0; i < frames; ++i) {
        // A quiet 440 Hz tone, so "did it play" is answerable by ear as well as
        // by counter. -30 dBFS: audible, not startling.
        float s = static_cast<float>(std::sin(g_phase) * 0.03);
        g_phase += 2.0 * 3.14159265358979 * 440.0 / 48000.0;
        for (uint32_t c = 0; c < g_channels; ++c) out[i * g_channels + c] = s;
    }
    g_frames.fetch_add(frames);
    return true;
}

int main() {
    std::printf("alsa_available(): %s\n", cordial::audio::alsa_available() ? "yes" : "NO");
    if (!cordial::audio::alsa_available()) return 1;
    auto stream = cordial::audio::make_alsa_stream();
    if (!stream) { std::printf("make_alsa_stream returned null\n"); return 1; }
    if (!stream->open(0, false, "Cordial (alsa probe)", nullptr, fill, nullptr)) {
        std::printf("open failed\n");
        return 1;
    }
    // `fill` is not called before `set_running`.
    g_channels = stream->channels();
    stream->set_running(true);
    std::printf("open ok: %u Hz, %u ch, %u bits, float=%d, burst %u\n",
                stream->rate_hz(), stream->channels(), stream->sample_bits(),
                (int)stream->sample_is_float(), stream->burst_frames());
    for (int i = 0; i < 5; ++i) {
        std::this_thread::sleep_for(std::chrono::milliseconds(400));
        std::printf("  t=%.1fs frames=%llu burst=%u silence_cycles=%llu\n",
                    (i + 1) * 0.4,
                    (unsigned long long)g_frames.load(), stream->burst_frames(),
                    (unsigned long long)stream->silence_cycles());
    }
    // set_running(false) must silence rather than tear down, and must be safe
    // to call from anywhere -- the rule the whole file is arranged around.
    stream->set_running(false);
    uint64_t before = g_frames.load();
    std::this_thread::sleep_for(std::chrono::milliseconds(400));
    std::printf("after set_running(false): engine frames %llu -> %llu (should not climb), "
                "silence_cycles %llu (should climb)\n",
                (unsigned long long)before, (unsigned long long)g_frames.load(),
                (unsigned long long)stream->silence_cycles());
    stream->close();
    std::printf("closed; is_open=%d\n", (int)stream->is_open());
    return g_frames.load() > 48000 ? 0 : 2;
}
