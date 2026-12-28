// Checks that the buffer-queue fill path pads an underrun with silence rather
// than replaying stale samples, an audible tone that has reached a developer's
// speakers (`testing::fill_pcm`). A pure function, so it needs no session and
// cannot make a sound.

#include "pipewire_backend.h"

#include <cassert>
#include <chrono>
#include <cstdlib>
#include <cstdio>
#include <cstring>

// The log bridge lives in the Rust runtime, which this binary does not link.
// Tracing is off here, so nothing reaches `cordial_log`.
extern "C" void cordial_log(int, const char*, const char*) {}
extern "C" bool cordial_log_enabled(int, const char*) { return false; }

using cordial::audio::testing::choose_output_target;
using cordial::audio::testing::fill_pcm;
using cordial::audio::testing::PendingBuffer;

namespace {

void a_full_queue_fills_the_buffer_exactly() {
    uint8_t source[8] = {1, 2, 3, 4, 5, 6, 7, 8};
    std::deque<PendingBuffer> pending;
    pending.push_back({source, sizeof(source), 0, nullptr});

    uint8_t dst[8];
    std::memset(dst, 0xAA, sizeof(dst));
    std::vector<void*> drained;
    uint32_t padded = fill_pcm(pending, dst, sizeof(dst), drained);

    assert(padded == 0);
    assert(std::memcmp(dst, source, sizeof(source)) == 0);
    assert(drained.size() == 1);
    assert(pending.empty());
    std::printf("ok: a_full_queue_fills_the_buffer_exactly\n");
}

void an_empty_queue_produces_silence_not_stale_bytes() {
    std::deque<PendingBuffer> pending;
    uint8_t dst[8];
    // A non-zero pattern, as a reused pw_stream buffer would hold, which must
    // not survive into the output.
    std::memset(dst, 0xAA, sizeof(dst));

    std::vector<void*> drained;
    uint32_t padded = fill_pcm(pending, dst, sizeof(dst), drained);

    assert(padded == sizeof(dst));
    for (uint8_t b : dst) {
        assert(b == 0);
    }
    assert(drained.empty());
    std::printf("ok: an_empty_queue_produces_silence_not_stale_bytes\n");
}

void a_short_queue_fills_what_it_has_and_pads_the_rest_with_silence() {
    uint8_t source[3] = {9, 9, 9};
    std::deque<PendingBuffer> pending;
    pending.push_back({source, sizeof(source), 0, nullptr});

    uint8_t dst[8];
    std::memset(dst, 0xAA, sizeof(dst));
    std::vector<void*> drained;
    uint32_t padded = fill_pcm(pending, dst, sizeof(dst), drained);

    assert(padded == 5);
    assert(std::memcmp(dst, source, sizeof(source)) == 0);
    for (size_t i = 3; i < 8; ++i) {
        assert(dst[i] == 0);
    }
    assert(drained.size() == 1);
    std::printf("ok: a_short_queue_fills_what_it_has_and_pads_the_rest_with_silence\n");
}

void a_partially_consumed_buffer_is_not_dropped_early() {
    uint8_t source[4] = {1, 2, 3, 4};
    std::deque<PendingBuffer> pending;
    pending.push_back({source, sizeof(source), 0, reinterpret_cast<void*>(0x1234)});

    uint8_t dst[2];
    std::vector<void*> drained;
    uint32_t padded = fill_pcm(pending, dst, sizeof(dst), drained);

    assert(padded == 0);
    assert(dst[0] == 1 && dst[1] == 2);
    // Not fully consumed yet: still queued, no drain callback due for it.
    assert(drained.empty());
    assert(pending.size() == 1);
    assert(pending.front().offset == 2);
    std::printf("ok: a_partially_consumed_buffer_is_not_dropped_early\n");
}

void multiple_buffers_are_drained_in_order_within_one_fill() {
    uint8_t a[2] = {1, 2};
    uint8_t b[2] = {3, 4};
    std::deque<PendingBuffer> pending;
    pending.push_back({a, sizeof(a), 0, reinterpret_cast<void*>(1)});
    pending.push_back({b, sizeof(b), 0, reinterpret_cast<void*>(2)});

    uint8_t dst[4];
    std::vector<void*> drained;
    uint32_t padded = fill_pcm(pending, dst, sizeof(dst), drained);

    assert(padded == 0);
    uint8_t expect[4] = {1, 2, 3, 4};
    assert(std::memcmp(dst, expect, sizeof(expect)) == 0);
    assert(drained.size() == 2);
    assert(drained[0] == reinterpret_cast<void*>(1));
    assert(drained[1] == reinterpret_cast<void*>(2));
    assert(pending.empty());
    std::printf("ok: multiple_buffers_are_drained_in_order_within_one_fill\n");
}

void clearing_the_queue_starts_the_index_again() {
    cordial::audio::PlaybackStream stream;
    uint8_t bytes[4] = {};
    assert(stream.enqueue(bytes, sizeof(bytes), nullptr));
    assert(stream.state().count == 1 && stream.state().index == 1);
    stream.clear();
    assert(stream.state().count == 0 && stream.state().index == 0);
    std::printf("ok: clearing_the_queue_starts_the_index_again\n");
}

// The privacy rule without a session: a `CaptureStream` never opened holds no
// PipeWire resource and leaves the open count at zero. It fails if `open()`
// moves into the constructor; the live case needs `pw-top`.
void a_capture_stream_holds_nothing_until_it_is_opened() {
    assert(cordial::audio::active_capture_streams() == 0);
    {
        cordial::audio::CaptureStream capture;
        assert(!capture.is_open());
        assert(cordial::audio::active_capture_streams() == 0);

        // A read from a stream that was never opened returns no samples
        // rather than blocking for some that will never arrive, and must not
        // open anything in order to answer.
        uint8_t buf[64];
        std::memset(buf, 0xAA, sizeof(buf));
        assert(capture.read(buf, sizeof(buf)) == 0);
        assert(cordial::audio::active_capture_streams() == 0);
    }
    assert(cordial::audio::active_capture_streams() == 0);
    std::printf("ok: a_capture_stream_holds_nothing_until_it_is_opened\n");
}

// ------------------------------------------------------- output device choice
//
// The chosen sink is present, it has gone, or nobody chose. The last two both
// give an empty target and only "gone" should warn.

void a_chosen_sink_that_is_present_is_the_target() {
    const std::vector<std::string> sinks = {
        "alsa_output.pci-0000_00_1f.3-platform-skl_hda_dsp_generic.HiFi__Speaker__sink",
        "bluez_output.AC_12_2F_9E_00_11.1",
    };
    bool fell_back = true; // deliberately wrong to start, so a no-op would fail
    assert(choose_output_target("bluez_output.AC_12_2F_9E_00_11.1", sinks, &fell_back) ==
           "bluez_output.AC_12_2F_9E_00_11.1");
    assert(!fell_back);
    std::printf("ok: a_chosen_sink_that_is_present_is_the_target\n");
}

void a_chosen_sink_that_has_gone_falls_back_to_the_default_and_says_so() {
    // Unplugged since it was chosen: targeting it would play into nowhere.
    const std::vector<std::string> sinks = {"alsa_output.pci-0000_00_1f.3.analog-stereo"};
    bool fell_back = false;
    assert(choose_output_target("bluez_output.AC_12_2F_9E_00_11.1", sinks, &fell_back).empty());
    assert(fell_back);
    std::printf("ok: a_chosen_sink_that_has_gone_falls_back_to_the_default_and_says_so\n");
}

void no_choice_follows_the_default_and_is_not_a_fallback() {
    const std::vector<std::string> sinks = {"alsa_output.pci-0000_00_1f.3.analog-stereo"};
    bool fell_back = true;
    assert(choose_output_target("", sinks, &fell_back).empty());
    // Not a fallback, or every user who never opened the setting would be
    // warned about a missing device.
    assert(!fell_back);
    std::printf("ok: no_choice_follows_the_default_and_is_not_a_fallback\n");
}

void an_empty_session_still_falls_back_rather_than_targeting_nothing() {
    // No sinks at all — a daemon that has just started, or one with every
    // device suspended out of the graph. The answer is the same as a missing
    // device and must not be "target it anyway and hope".
    bool fell_back = false;
    assert(choose_output_target("alsa_output.anything", {}, &fell_back).empty());
    assert(fell_back);
    std::printf("ok: an_empty_session_still_falls_back_rather_than_targeting_nothing\n");
}

void matching_is_exact_rather_than_by_prefix_or_description() {
    // Sinks on one card share a long prefix and differ by a suffix, so a prefix
    // match would pick whichever came first.
    const std::vector<std::string> sinks = {
        "alsa_output.pci-0000_00_1f.3-platform-skl_hda_dsp_generic.HiFi__HDMI1__sink",
        "alsa_output.pci-0000_00_1f.3-platform-skl_hda_dsp_generic.HiFi__HDMI2__sink",
    };
    bool fell_back = false;
    assert(choose_output_target(
               "alsa_output.pci-0000_00_1f.3-platform-skl_hda_dsp_generic.HiFi__HDMI2__sink",
               sinks, &fell_back) ==
           "alsa_output.pci-0000_00_1f.3-platform-skl_hda_dsp_generic.HiFi__HDMI2__sink");
    assert(!fell_back);

    // And the description a user reads is not a routing target.
    fell_back = false;
    assert(choose_output_target("Built-in Audio Digital Stereo (HDMI 2)", sinks, &fell_back)
               .empty());
    assert(fell_back);
    std::printf("ok: matching_is_exact_rather_than_by_prefix_or_description\n");
}

void a_null_fell_back_pointer_is_allowed() {
    // `resolve_output_target` always passes one, but a caller that only wants
    // the target should not have to invent somewhere to put the flag.
    assert(choose_output_target("x", {"x"}, nullptr) == "x");
    assert(choose_output_target("x", {"y"}, nullptr).empty());
    std::printf("ok: a_null_fell_back_pointer_is_allowed\n");
}

/// The factory always returns a stream (ADR-023). `aaudio.cpp` relies on it
/// without testing, and a machine with no PipeWire is where a null would show.
void the_factory_always_returns_a_stream() {
    auto stream = cordial::audio::make_output_stream();
    assert(stream != nullptr);
    assert(!stream->is_open());
    assert(!stream->is_running());
    std::printf("ok: the_factory_always_returns_a_stream\n");
}

/// `CORDIAL_AUDIO_HOST` names a backend, falls back rather than failing, and is
/// read once: it is cached, so a later `setenv` must change nothing.
void the_host_backend_is_read_once() {
    // Unset means "detect", which `host_backend_name` spells "auto". The value
    // is cached on first read.
    const char* first = cordial::audio::host_backend_name();
    assert(std::strcmp(first, "auto") == 0);
    ::setenv("CORDIAL_AUDIO_HOST", "something-that-does-not-exist", 1);
    assert(std::strcmp(cordial::audio::host_backend_name(), first) == 0);
    ::unsetenv("CORDIAL_AUDIO_HOST");
    std::printf("ok: the_host_backend_is_read_once\n");
}

/// A PipeWire that is still starting when sound is first wanted must not cost
/// the whole run its audio. The first attempt fails, the daemon comes up, and a
/// later caller has to get the connection.
void a_connection_that_failed_is_retried_once_the_wait_has_passed() {
    using cordial::audio::testing::RetryingSlot;
    using Clock = std::chrono::steady_clock;
    int session = 0;
    bool daemon_up = false;
    int connects = 0;
    Clock::time_point t{};
    auto now = [&] { return t; };
    auto connect = [&](bool) -> int* {
        ++connects;
        return daemon_up ? &session : nullptr;
    };

    RetryingSlot<int> slot(std::chrono::seconds(5));
    assert(slot.get(connect, now) == nullptr);
    assert(connects == 1);

    // Inside the wait nobody is asked again, even though the daemon is now up:
    // a wedged one costs three seconds a try.
    daemon_up = true;
    t += std::chrono::seconds(2);
    assert(slot.get(connect, now) == nullptr);
    assert(connects == 1);

    t += std::chrono::seconds(4);
    assert(slot.get(connect, now) == &session);
    assert(connects == 2);

    // A success is kept: no further connects, however long it has been.
    t += std::chrono::hours(1);
    assert(slot.get(connect, now) == &session);
    assert(connects == 2);
    std::printf("ok: a_connection_that_failed_is_retried_once_the_wait_has_passed\n");
}

/// The connector is told which attempt it is, so the repeated failures of a
/// daemon that never comes up are logged once rather than on every retry.
void only_the_first_attempt_is_marked_first() {
    using cordial::audio::testing::RetryingSlot;
    using Clock = std::chrono::steady_clock;
    Clock::time_point t{};
    auto now = [&] { return t; };
    std::vector<bool> seen;
    auto connect = [&](bool first) -> int* {
        seen.push_back(first);
        return nullptr;
    };
    RetryingSlot<int> slot(std::chrono::seconds(5));
    for (int i = 0; i < 3; ++i) {
        slot.get(connect, now);
        t += std::chrono::seconds(6);
    }
    assert((seen == std::vector<bool>{true, false, false}));
    assert(slot.attempts() == 3);
    std::printf("ok: only_the_first_attempt_is_marked_first\n");
}

/// The control: the old behaviour was a retry wait of forever, and it is what a
/// slot configured that way still does. Without the retry above, the previous
/// test fails here.
void a_slot_that_never_retries_keeps_its_first_failure() {
    using cordial::audio::testing::RetryingSlot;
    using Clock = std::chrono::steady_clock;
    Clock::time_point t{};
    auto now = [&] { return t; };
    int session = 0;
    int connects = 0;
    bool daemon_up = false;
    auto connect = [&](bool) -> int* {
        ++connects;
        return daemon_up ? &session : nullptr;
    };
    RetryingSlot<int> slot(Clock::duration::max());
    assert(slot.get(connect, now) == nullptr);
    daemon_up = true;
    t += std::chrono::hours(24);
    assert(slot.get(connect, now) == nullptr);
    assert(connects == 1);
    std::printf("ok: a_slot_that_never_retries_keeps_its_first_failure\n");
}

void a_live_change_of_sink_is_seen_by_the_next_reader_and_says_what_it_could_not_do() {
    // The seed comes from the environment, once. This is the only reader in this
    // binary, so nothing has consumed it yet.
    ::setenv("CORDIAL_AUDIO_SINK", "sink-from-the-environment", 1);
    assert(cordial::audio::configured_output_device() == "sink-from-the-environment");

    // No stream is open, so nothing can be moved and no session is touched. The
    // value still changes, because a stream opened a moment later must use it,
    // and the answer says nothing moved rather than implying it did.
    cordial::audio::OutputSwitch r = cordial::audio::set_output_device("sink-b");
    assert(cordial::audio::configured_output_device() == "sink-b");
    assert(r.moved == 0);
    assert(!r.note.empty());

    // Control: the opposite change flips it back, and empty is the default.
    r = cordial::audio::set_output_device("");
    assert(cordial::audio::configured_output_device().empty());
    assert(r.moved == 0);

    // And the environment is not read a second time: it would undo the above.
    assert(cordial::audio::configured_output_device().empty());
    ::unsetenv("CORDIAL_AUDIO_SINK");
    std::printf("ok: a_live_change_of_sink_is_seen_by_the_next_reader_and_says_what_it_could_not_do\n");
}

// ------------------------------------------------------ input device choice
//
// The same three answers for the microphone, plus its privacy property:
// choosing or changing one must not open it.

void a_chosen_source_is_the_target_a_missing_one_falls_back_and_none_is_not_a_fallback() {
    using cordial::audio::testing::choose_input_target;
    const std::vector<std::string> sources = {
        "alsa_input.usb-Headset-00.mono-fallback",
        "alsa_input.pci-0000_00_1f.3.analog-stereo",
    };
    bool fell_back = true;
    assert(choose_input_target("alsa_input.usb-Headset-00.mono-fallback", sources, &fell_back) ==
           "alsa_input.usb-Headset-00.mono-fallback");
    assert(!fell_back);

    // Unplugged since it was chosen: the default, said out loud.
    assert(choose_input_target("alsa_input.usb-Gone", sources, &fell_back).empty());
    assert(fell_back);

    // Never chosen is the ordinary case and is not a fallback from anything.
    assert(choose_input_target("", sources, &fell_back).empty());
    assert(!fell_back);

    // A sink's name is not a source's, and must not match one.
    assert(choose_input_target("alsa_output.pci-0000_00_1f.3.analog-stereo", sources, &fell_back)
               .empty());
    assert(fell_back);
    std::printf("ok: a_chosen_source_is_the_target_a_missing_one_falls_back_and_none_is_not_a_fallback\n");
}

/// **The microphone rule, for the picker.** Seeding, changing and reading the
/// choice, and calling `cordial_audio_sources` with a null out-pointer, must
/// open no capture stream, and a change with nothing recording must say there
/// was nothing to move. `audio_devices.rs` checks this with a real session.
void choosing_a_microphone_opens_no_microphone() {
    assert(cordial::audio::active_capture_streams() == 0);
    ::setenv("CORDIAL_AUDIO_SOURCE", "source-from-the-environment", 1);
    assert(cordial::audio::configured_input_device() == "source-from-the-environment");
    assert(cordial::audio::active_capture_streams() == 0);

    cordial::audio::OutputSwitch r = cordial::audio::set_input_device("source-b");
    assert(cordial::audio::configured_input_device() == "source-b");
    assert(r.moved == 0);
    assert(!r.note.empty());
    assert(cordial::audio::active_capture_streams() == 0);

    // Control: the opposite change flips it back, and empty is the default.
    r = cordial::audio::set_input_device("");
    assert(cordial::audio::configured_input_device().empty());
    assert(cordial::audio::active_capture_streams() == 0);

    // The environment is read once, and the sink's choice is a separate thing.
    assert(cordial::audio::configured_input_device().empty());
    assert(cordial::audio::configured_output_device().empty());
    ::unsetenv("CORDIAL_AUDIO_SOURCE");

    // Resolving "no choice" walks no registry and opens nothing.
    assert(cordial::audio::resolve_input_target("").empty());
    assert(cordial::audio::active_capture_streams() == 0);
    std::printf("ok: choosing_a_microphone_opens_no_microphone\n");
}

void a_latency_that_is_not_a_number_of_frames_asks_for_nothing() {
    using cordial::audio::output_latency_frames;
    ::unsetenv("CORDIAL_AUDIO_LATENCY");
    assert(output_latency_frames() == 0);
    ::setenv("CORDIAL_AUDIO_LATENCY", "256", 1);
    assert(output_latency_frames() == 256);
    for (const char* bad : {"", "low", "-1", "256/48000", "99999", "99999999999999999999999"}) {
        ::setenv("CORDIAL_AUDIO_LATENCY", bad, 1);
        assert(output_latency_frames() == 0);
    }
    ::unsetenv("CORDIAL_AUDIO_LATENCY");
    std::printf("ok: a_latency_that_is_not_a_number_of_frames_asks_for_nothing\n");
}

} // namespace

int main() {
    // These two are read once and cached, so a developer who builds with either
    // set in the shell would otherwise fail a check that is about the code.
    ::unsetenv("CORDIAL_AUDIO_HOST");
    ::unsetenv("CORDIAL_AUDIO_SINK");
    ::unsetenv("CORDIAL_AUDIO_SOURCE");
    a_full_queue_fills_the_buffer_exactly();
    an_empty_queue_produces_silence_not_stale_bytes();
    a_short_queue_fills_what_it_has_and_pads_the_rest_with_silence();
    a_partially_consumed_buffer_is_not_dropped_early();
    multiple_buffers_are_drained_in_order_within_one_fill();
    clearing_the_queue_starts_the_index_again();
    a_capture_stream_holds_nothing_until_it_is_opened();
    a_chosen_sink_that_is_present_is_the_target();
    a_chosen_source_is_the_target_a_missing_one_falls_back_and_none_is_not_a_fallback();
    a_chosen_sink_that_has_gone_falls_back_to_the_default_and_says_so();
    no_choice_follows_the_default_and_is_not_a_fallback();
    an_empty_session_still_falls_back_rather_than_targeting_nothing();
    matching_is_exact_rather_than_by_prefix_or_description();
    a_null_fell_back_pointer_is_allowed();
    the_factory_always_returns_a_stream();
    the_host_backend_is_read_once();
    a_connection_that_failed_is_retried_once_the_wait_has_passed();
    only_the_first_attempt_is_marked_first();
    a_slot_that_never_retries_keeps_its_first_failure();
    a_live_change_of_sink_is_seen_by_the_next_reader_and_says_what_it_could_not_do();
    choosing_a_microphone_opens_no_microphone();
    a_latency_that_is_not_a_number_of_frames_asks_for_nothing();
    std::printf("all pipewire_backend checks passed\n");
    return 0;
}
