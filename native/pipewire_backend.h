// The host audio interface: PipeWire playback and capture streams, and the
// backend seam AAudio plays through (ADR-023). No sound library is linked.
//
// No PipeWire types here, so `opensles.cpp` compiles the same with or without
// pipewire-devel (see the top of `pipewire_backend.cpp`).

#include <atomic>
#include <chrono>
#include <cstddef>
#include <cstdint>
#include <deque>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

namespace cordial::audio {

/// True once a PipeWire session has been confirmed reachable by a round trip.
/// The result is cached, so this is cheap to call.
///
/// False covers headers absent at build time, the library absent at run time and
/// no session behind it, since the caller's response is the same: report
/// failure rather than hand back an engine with no audio.
bool pipewire_available();

/// One PipeWire node that carries audio, as the registry describes it.
///
/// Copied verbatim from the node's global properties. Turning it into
/// `android.media.AudioDeviceInfo.TYPE_*` is `audio_classes.cpp`'s job.
struct DeviceInfo {
    /// The PipeWire global id, used unchanged as `AudioDeviceInfo.getId()`:
    /// unique and stable while connected, which is all Android requires.
    uint32_t id = 0;
    /// `node.name`: the stable routing target (`alsa_output.pci-...`), which
    /// is what a stream sets `PW_KEY_TARGET_OBJECT` to. Not shown to a user.
    std::string node_name;
    /// `node.description`: what the user's own volume control calls this
    /// device, and therefore what `getProductName()` must return if the
    /// device picker is to be recognisable.
    std::string description;
    /// `node.nick`, when set: the short form ("Speaker", "HDMI 1").
    std::string nick;
    /// `object.path` ("alsa:acp:sofhdadsp:3:playback", "bluez5:..."), whose
    /// prefix names the SPA plugin: the most reliable signal for the Android
    /// device type, since nobody can rename it.
    std::string object_path;
    /// `media.class` was `Audio/Source` rather than `Audio/Sink`; i.e. this
    /// device records. Maps straight onto `AudioDeviceInfo.isSource()`.
    bool is_source = false;
    /// This node is the one the `default` metadata's `default.audio.sink` /
    /// `default.audio.source` key names, the device the user's desktop
    /// sends audio to when nothing has asked for anything else.
    bool is_default = false;
};

/// Every audio sink and source the session has, defaults marked.
///
/// **This opens no stream of any kind**, and the privacy gate in
/// `audio_classes.cpp` rests on that. Empty when no session is reachable; report
/// "no devices" rather than a plausible substitute.
std::vector<DeviceInfo> enumerate_devices();

/// The block a playback stream should ask its server for, in frames:
/// `CORDIAL_AUDIO_LATENCY`, which the launcher sets from its Audio latency row.
/// Zero, ask for nothing, where that is absent or not a number of frames
/// (ADR-097).
uint32_t output_latency_frames();

/// The PipeWire sink Cordial plays into, as a `node.name`. Seeded from
/// `CORDIAL_AUDIO_SINK` (set by the shell's Audio row) and replaced by
/// [`set_output_device`]. Returned by value, since it can change under the
/// caller.
///
/// Empty means follow the session's default sink, *and keep following it*. Do
/// not write today's default in here, which would pin the user to it.
///
/// `node.name` because a global id renumbers on replug and `node.description` is
/// localised and renamable.
std::string configured_output_device();

/// What [`set_output_device`] did.
struct OutputSwitch {
    /// Playback streams re-aimed while they were playing.
    size_t moved = 0;
    /// Set when the answer is not simply "moved them all" (nothing playing, no
    /// session, a backend with no sinks). It reaches the shell: a setting that
    /// claims to have applied and did not is what ADR-044 is against.
    std::string note;
};

/// Change the sink mid-game. `name` is a `node.name`, empty for the default.
///
/// **The engine's streams are not recreated**, so the objects FMOD holds stay
/// valid. Only the link moves, by writing `target.object` into the `default`
/// metadata as `pw-metadata` does. **Updating the stream's own properties does
/// not do this** (WirePlumber 0.5.14: success, and the link stayed).
OutputSwitch set_output_device(const std::string& name);

/// The source Cordial has been asked to record from, as a `node.name`; empty
/// means follow the session's default. The input twin of
/// [`configured_output_device`], seeded from `CORDIAL_AUDIO_SOURCE` and replaced
/// by [`set_input_device`]. **Reading it opens nothing.**
std::string configured_input_device();

/// Change the microphone. `name` is a `node.name`, empty for the default.
///
/// An open capture stream is re-linked in place as [`set_output_device`] does;
/// otherwise the choice applies when one opens. **Nothing here opens a capture
/// stream.**
OutputSwitch set_input_device(const std::string& name);

/// The node a capture stream should connect to, given what the user asked for.
/// Empty in, empty out, with no registry walk.
///
/// The twin of [`resolve_output_target`]: an unplugged source falls back to the
/// default and says so, rather than recording nothing. Empty means "the default"
/// to PipeWire; `audio_classes.cpp` resolves it to the default's name.
std::string resolve_input_target(const std::string& requested);

/// The node a playback stream should connect to. Empty in, empty out, with no
/// registry walk.
///
/// **A device that has gone must not become silence**, which targeting an absent
/// node produces, so it falls back to the default and says so on stderr.
std::string resolve_output_target(const std::string& requested);

/// How many `CaptureStream`s currently hold an open `pw_stream`, so the privacy
/// requirement can be checked: `audio_classes.cpp` logs it when recording stops
/// and the test binary asserts enumeration leaves it at zero.
uint32_t active_capture_streams();

/// One playback stream, backed by one `pw_stream`; `opensles.cpp` owns one per
/// realized `AudioPlayer`.
///
/// The contract is `SLAndroidSimpleBufferQueueItf`'s: `enqueue` copies nothing,
/// so the caller's buffer must stay valid and unmodified until its drain
/// callback fires. The callback runs with the queue's mutex released, so it may
/// call `enqueue` again.
class PlaybackStream {
public:
    PlaybackStream();
    ~PlaybackStream();

    PlaybackStream(const PlaybackStream&) = delete;
    PlaybackStream& operator=(const PlaybackStream&) = delete;

    /// Creates and connects the `pw_stream` in exactly the format described.
    /// `rate_hz` is Hz (`opensles.cpp` divides the spec's milliHertz).
    /// Combinations this backend cannot describe return false rather than
    /// guessing.
    ///
    /// `target_node_name` aims the stream at a sink by `node.name`, empty for the
    /// default; it goes through [`resolve_output_target`].
    bool open(uint32_t rate_hz, uint32_t channels, uint32_t bits_per_sample,
              uint32_t container_bits, bool big_endian, uint32_t max_pending_buffers,
              const std::string& target_node_name);

    void close();

    /// Queues `size` bytes of interleaved PCM. Never blocks: returns false if
    /// the player's declared buffer count is already pending, which the caller
    /// reports as `SL_RESULT_BUFFER_INSUFFICIENT`.
    bool enqueue(const void* data, uint32_t size, void* buffer_context);

    /// Discards every pending buffer without invoking the drain callback for
    /// any of them, matching `SLAndroidSimpleBufferQueueItf::Clear`, which
    /// is a discard, not a fast-forward.
    void clear();

    /// Called from PipeWire's thread once an enqueued buffer has been copied
    /// out. There is exactly one callback, as with `RegisterCallback`.
    using DrainCallback = void (*)(void* buffer_context, void* user);
    void set_drain_callback(DrainCallback cb, void* user);

    void set_active(bool active);
    void set_volume_linear(float linear);
    void set_mute(bool mute);

    struct QueueState {
        uint32_t count; ///< buffers currently pending (mirrors `SLAndroidSimpleBufferQueueState.count`)
        uint32_t index; ///< buffers enqueued since the last `open`/`clear` (mirrors `.index`)
    };
    QueueState state() const;

private:
    struct Impl;
    Impl* impl_;
};
/// What the AAudio shim needs from a host audio backend (ADR-023).
///
/// Whatever calls `FillCallback` must not lock, allocate, free, log or make a
/// syscall on that path. `set_running` is the one method safe to call from it.
class OutputStream {
public:
    virtual ~OutputStream() = default;

    /// Fill `frames` frames of interleaved PCM at `dst`, in the negotiated
    /// format. Returns false to ask that the stream stop being pulled; the
    /// AAudio callback's `AAUDIO_CALLBACK_RESULT_STOP`.
    using FillCallback = bool (*)(void* dst, uint32_t frames, void* user);

    virtual bool open(uint32_t sample_bits, bool is_float, const char* node_description,
                      const char* target_node_name, FillCallback cb, void* user) = 0;
    virtual void close() = 0;
    virtual bool is_open() const = 0;
    virtual void set_running(bool running) = 0;
    virtual bool is_running() const = 0;
    virtual uint32_t rate_hz() const = 0;
    virtual uint32_t channels() const = 0;
    virtual uint32_t sample_bits() const = 0;
    virtual bool sample_is_float() const = 0;
    virtual uint32_t burst_frames() const = 0;
    virtual uint64_t silence_cycles() const = 0;
};

/// Stands in for a sound server that has gone: takes audio from the engine at
/// the pace it was taken before and drops it. FMOD closes a stream that asks for
/// nothing for a second, and one failed reopen leaves the game silent for good
/// (ADR-023).
class Discard {
public:
    static constexpr uint32_t kTickMs = 10;

    /// Once every `kTickMs`, on the thread that otherwise runs `fill`. Whole
    /// bursts only, the size the engine knows. False if the engine asked to stop.
    bool tick(uint32_t rate, uint32_t burst, uint32_t frame_bytes,
              OutputStream::FillCallback fill, void* user) {
        if (burst == 0) return true;
        buffer_.resize(static_cast<size_t>(burst) * frame_bytes);
        for (owed_ += rate * kTickMs / 1000; owed_ >= burst; owed_ -= burst) {
            if (!fill(buffer_.data(), burst, user)) return false;
        }
        return true;
    }

private:
    std::vector<uint8_t> buffer_;
    uint32_t owed_ = 0;
};

/// The host backend asked for, as `CORDIAL_AUDIO_HOST` spells it. Read once and
/// announced at startup.
///
/// **Separate from `CORDIAL_AUDIO`** (ADR-023): that picks which *Android* API
/// FMOD uses, and every combination with a host backend is meaningful.
const char* host_backend_name();

/// The backend this run will use: `host_backend_name()` if one was named, else
/// the first that answers a probe.
const char* effective_backend_name();

/// Whether sound can come out on this host, by whichever backend was resolved.
///
/// **A one-way door must ask this**, not `pipewire_available()`, or
/// `CORDIAL_AUDIO_HOST` is inert on the machines that need it.
bool host_backend_available();

/// Whether a PulseAudio server answered, proved by connecting to one.
/// `supportsAAudio()` is a one-way door, so a backend that says yes and cannot
/// open leaves the session silent (ADR-023).
bool pulse_available();

/// A PulseAudio stream, or null on a build without the headers.
///
/// Declared here so the backend can be exercised directly. **Waiting for the
/// engine to open audio is not a test**: it opened on one healthy launch in six.
std::unique_ptr<OutputStream> make_pulse_stream();

/// Whether an ALSA PCM could be opened, proved by opening and closing a device,
/// cached for that reason. See [`pulse_available`] for why it must be proved.
bool alsa_available();

/// An ALSA stream, or null on a build without the headers.
std::unique_ptr<OutputStream> make_alsa_stream();

/// Whether `/dev/dsp` (or `CORDIAL_AUDIO_DEVICE`) can be opened.
///
/// **The probe opens the device**, usually exclusive on OSS, so it briefly takes
/// sound from whatever holds it. Cached; see `oss_backend.cpp`.
bool oss_available();

/// An OSS output stream. `/dev/dsp` and three ioctls; no server, no library.
/// The one backend that works on a machine running no sound daemon at all.
std::unique_ptr<OutputStream> make_oss_stream();

/// A stream on whichever host backend this run selected. Never null: a backend
/// that cannot work fails in `open`.
std::unique_ptr<OutputStream> make_output_stream();


/// One *pulled* playback stream: PipeWire's `process()` calls the owner's
/// callback with PipeWire's own buffer, AAudio's shape.
///
/// **Nothing on this path may lock, allocate, free, log or make a syscall.** With
/// no mutex, the AB-BA against PipeWire's thread-loop lock (see
/// `AudioDevice::close`) cannot form.
///
/// **The format is PipeWire's to choose**: the engine sets no rate or channel
/// count and reads back what it got (docs/analysis/aaudio-contract.md).
class CallbackStream : public OutputStream {
public:
    CallbackStream();
    ~CallbackStream() override;

    CallbackStream(const CallbackStream&) = delete;
    CallbackStream& operator=(const CallbackStream&) = delete;

    /// `sample_bits`/`is_float` describe the format to ask for; 0 bits means no
    /// preference, which offers PipeWire's float and converts nothing. Blocks
    /// until a format is negotiated and one cycle has run, so `rate_hz`,
    /// `channels` and `burst_frames` are measured when this returns true.
    ///
    /// `target_node_name` is the sink's `node.name`, empty or null for the
    /// default; see [`resolve_output_target`].
    bool open(uint32_t sample_bits, bool is_float, const char* node_description,
              const char* target_node_name, FillCallback cb, void* user) override;

    void close() override;
    bool is_open() const override;

    /// Whether PipeWire is asked for frames. False writes silence rather than
    /// disconnecting, so it is safe inside the fill callback, where
    /// `AAudioStream_requestStop` may be called and taking the loop lock would
    /// deadlock.
    void set_running(bool running) override;
    bool is_running() const override;

    uint32_t rate_hz() const override;
    uint32_t channels() const override;
    /// Bits per sample of the negotiated format, and whether it is float.
    uint32_t sample_bits() const override;
    bool sample_is_float() const override;
    /// Frames PipeWire asked for on the most recent cycle: the graph
    /// quantum, and the only truthful answer to `getFramesPerBurst`.
    uint32_t burst_frames() const override;

    /// Cycles that had to be filled with silence while the stream was
    /// running. See the note in `aaudio.cpp` on why this is not, and cannot
    /// be, Android's `getXRunCount` number.
    uint64_t silence_cycles() const override;

private:
    struct Impl;
    Impl* impl_;
};

/// Roblox's voice mute, set through
/// `AppRtcDeviceWrapper.wrapSetCommunicationMute`; `AAudioStream_read` zeroes
/// its output while it is set. It mutes content, not the stream, which stays
/// open as on Android.
inline std::atomic<bool>& voice_muted() {
    static std::atomic<bool> muted{false};
    return muted;
}

/// One capture stream. **It holds no PipeWire resource until `open()`, and none
/// once `close()` returns.** There is no paused or muted state: neither puts out
/// the desktop's microphone indicator.
///
/// The read side is a ring buffer owned here, so a reader that stops pulling
/// does not keep anything alive.
class CaptureStream {
public:
    CaptureStream();
    ~CaptureStream();

    CaptureStream(const CaptureStream&) = delete;
    CaptureStream& operator=(const CaptureStream&) = delete;

    /// Connects a `pw_stream` capturing S16 PCM, from `target_node_name` if
    /// non-empty, else the default source.
    ///
    /// **This is the only function in Cordial that opens the microphone.** Call
    /// it only on a path the engine asked to record on:
    /// `AudioRecord.startRecording`, `WebRtcAudioRecord.startRecording`, OpenSL's
    /// recorder transition or `AAudioStream_requestStart`.
    bool open(uint32_t rate_hz, uint32_t channels, const std::string& target_node_name);

    /// Destroys the underlying `pw_stream` and drops every buffered sample.
    /// Idempotent, so the double-stop that a `stop()` followed by a
    /// `release()` produces costs nothing and is not an error.
    void close();

    bool is_open() const;

    /// True after PipeWire reports that this capture stream entered its error
    /// state. Cleared by the next successful `open`, so AAudio can translate
    /// a live backend failure into its DISCONNECTED state and error callback.
    bool failed() const;

    /// Copies up to `size` bytes of captured S16 PCM into `dst` and returns the
    /// count. Returns 0 rather than blocking when closed or empty.
    uint32_t read(void* dst, uint32_t size);

    /// Bytes the ring dropped since `open` because the reader was too slow.
    /// `AAudioStream_getXRunCount` reports it in frames for input; see
    /// `aaudio.cpp` for why output has no equivalent.
    uint64_t dropped_bytes() const;

private:
    struct Impl;
    Impl* impl_;
};

/// For `pipewire_backend_test.cpp`, to check underrun padding without a session,
/// hardware or sound: stale buffer contents replayed are an audible tone.
namespace testing {

/// One connection to something that may not be up yet: a success is kept for the
/// process, a failure only for `retry_after`, so a daemon that starts after the
/// client is still picked up without asking a wedged one (three seconds a try)
/// on every call.
///
/// The connector and clock are passed in so the rule can be tested.
template <class T>
class RetryingSlot {
public:
    using Clock = std::chrono::steady_clock;

    explicit RetryingSlot(Clock::duration retry_after) : retry_after_(retry_after) {}

    /// `connect(first_attempt)` returns the connection or null. `now()` is read
    /// after it returns, so the wait is counted from when a failure ended and
    /// not from when it began.
    template <class Connect, class Now>
    T* get(Connect&& connect, Now&& now) {
        std::lock_guard<std::mutex> lock(mutex_);
        if (value_) return value_;
        if (attempts_ > 0 && now() - last_attempt_ < retry_after_) return nullptr;
        const bool first = attempts_ == 0;
        ++attempts_;
        value_ = connect(first);
        last_attempt_ = now();
        return value_;
    }

    int attempts() const {
        std::lock_guard<std::mutex> lock(mutex_);
        return attempts_;
    }

private:
    mutable std::mutex mutex_;
    Clock::duration retry_after_;
    Clock::time_point last_attempt_{};
    T* value_ = nullptr;
    int attempts_ = 0;
};

struct PendingBuffer {
    const uint8_t* data;
    uint32_t size;
    uint32_t offset;
    void* context;
};

/// [`resolve_output_target`] without the registry walk, so both answers can be
/// tested. `*fell_back` is true only when a named sink is gone, never for an
/// empty request.
std::string choose_output_target(const std::string& requested,
                                 const std::vector<std::string>& available_sinks,
                                 bool* fell_back);

/// The input twin of [`choose_output_target`]: the same rule over the list of
/// sources instead of sinks, kept as its own name so a call site reads as what
/// it is and a later difference between the two has somewhere to go.
std::string choose_input_target(const std::string& requested,
                                const std::vector<std::string>& available_sources,
                                bool* fell_back);

/// Copies from the front of `pending` into `dst[0, want)`, popping emptied
/// buffers (their contexts into `drained_contexts`, in order) and zero-filling
/// any shortfall, whose size is returned. Factored out of
/// `PlaybackStream::Impl::process()`, which needs a live stream.
uint32_t fill_pcm(std::deque<PendingBuffer>& pending, uint8_t* dst, uint32_t want,
                   std::vector<void*>& drained_contexts);

} // namespace testing

} // namespace cordial::audio

