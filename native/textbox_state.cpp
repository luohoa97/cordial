// The focused text box: which one it is, its spec and its text. See
// textbox_state.h.

#include "textbox_state.h"
#include "cordial_log.h"

#include <atomic>
#include <cstring>
#include <mutex>
#include <string>

namespace {
std::atomic<long long> g_textbox_handle{0};
std::mutex g_textbox_mutex;
std::string g_textbox_text;
/// The focused box's spec, and whether one was ever supplied. Guarded by
/// `g_textbox_mutex` alongside the text, which it always arrives with.
CordialTextBoxInfo g_textbox_info{};
bool g_textbox_info_known = false;
/// The most recently constructed `NativeTextBoxInfo`. The engine builds the
/// object before handing it to `showKeyboard`, and this is the fallback if it
/// arrives null there. The trace says which of the two supplied the spec.
CordialTextBoxInfo g_textbox_last_built{};
bool g_textbox_last_built_known = false;
/// Bumped on every focus change so the input side can tell "same box, keep
/// editing" from "new box, reseed the buffer" without comparing handles — a
/// handle can be reused after a box is destroyed.
std::atomic<unsigned> g_textbox_generation{0};
/// Bumped by `onLuaTextBoxPropertyChangedCallback`, and deliberately not
/// `g_textbox_generation`: that one means a different box has focus, so
/// `android::input` reseeds its edit buffer and discards queued typing. This
/// one only tells `WaylandWindow::polled_textbox_info`
/// (crates/cordial-runtime/src/android/wayland/textbox.rs) that the focused
/// box's geometry may be stale.
std::atomic<unsigned> g_textbox_property_generation{0};
/// The text `onLuaTextBoxChangedCallback` last delivered, the focus generation
/// it arrived under, and a counter that moves each time one arrives. Guarded
/// by `g_textbox_mutex` except the counter, which the pump reads every tick.
///
/// Kept apart from `g_textbox_text`, which is `showKeyboard`'s snapshot and what
/// a refocus reseeds from. The generation tag lets the consumer drop a push
/// meant for the previous box: the engine can clear a chat box on the same tick
/// the focus moves.
std::string g_engine_text;
unsigned g_engine_text_focus_generation = 0;
std::atomic<unsigned> g_engine_text_generation{0};

/// Every slot, named where a name has been earned and numbered where it has
/// not. `textColor` is printed in hex, the form that identified it as a colour.
/// Keep all fifteen here: a trace that drops a field misleads whoever reads it.
void trace_textbox_info(const char* source, const CordialTextBoxInfo& i) {
    cordial_logf(CORDIAL_LOG_TRACE, "input::text",
            "textbox spec from %s x=%g y=%g w=%g h=%g fontSize=%g "
            "multiline=%d xAlign=%d yAlign=%d textColor=%#x font=%d "
            "textInputType=%d returnKeyType=%d manualFocusRelease=%d "
            "textWrapped=%d z14=%d",
            source, static_cast<double>(i.x), static_cast<double>(i.y),
            static_cast<double>(i.width), static_cast<double>(i.height),
            static_cast<double>(i.font_size), i.multiline, i.x_alignment,
            i.y_alignment, static_cast<unsigned>(i.text_color), i.font,
            i.text_input_type, i.return_key_type, i.manual_focus_release,
            i.text_wrapped, i.z14);
}
} // namespace

extern "C" void cordial_textbox_last_built(const CordialTextBoxInfo* info) {
    if (!info) return;
    std::lock_guard<std::mutex> lock(g_textbox_mutex);
    g_textbox_last_built = *info;
    g_textbox_last_built_known = true;
}

extern "C" void cordial_textbox_focused(long long handle, const char* text,
                                        const CordialTextBoxInfo* info) {
    const bool trace = cordial_log_enabled(CORDIAL_LOG_TRACE, "input::text");
    if (trace) {
        cordial_logf(CORDIAL_LOG_TRACE, "input::text", "textbox focused handle=%lld current=%zu bytes",
                handle, text ? strlen(text) : 0);
    }
    {
        std::lock_guard<std::mutex> lock(g_textbox_mutex);
        g_textbox_text = text ? text : "";
        const char* source = nullptr;
        if (info) {
            g_textbox_info = *info;
            g_textbox_info_known = true;
            source = "showKeyboard";
        } else if (g_textbox_last_built_known) {
            g_textbox_info = g_textbox_last_built;
            g_textbox_info_known = true;
            source = "last <init>";
        } else {
            // Neither path produced one. Keeping the previous box's numbers
            // would be worse than admitting the gap: an editor styled from a
            // stale spec sits in the wrong place and looks like a layout bug
            // rather than a missing value.
            g_textbox_info = CordialTextBoxInfo{};
            g_textbox_info_known = false;
        }
        if (trace) {
            if (source) {
                trace_textbox_info(source, g_textbox_info);
            } else {
                cordial_logf(CORDIAL_LOG_TRACE, "input::text", "textbox spec unavailable");
            }
        }
        // Under the lock, or text the engine sends for this box just now is
        // tagged with the last box's generation and dropped.
        g_textbox_handle.store(handle, std::memory_order_release);
        g_textbox_generation.fetch_add(1, std::memory_order_acq_rel);
    }
}

extern "C" void cordial_textbox_blurred() {
    cordial_logf(CORDIAL_LOG_TRACE, "input::text", "textbox blurred");
    {
        // The spec goes with the focus. A caller that kept drawing an editor
        // from the last known geometry would leave one over an unfocused box.
        std::lock_guard<std::mutex> lock(g_textbox_mutex);
        g_textbox_info_known = false;
        g_textbox_handle.store(0, std::memory_order_release);
        g_textbox_generation.fetch_add(1, std::memory_order_acq_rel);
    }
}

/// The focused box's handle, or 0 when nothing is focused. A 0 here is why
/// text must not be sent at all, rather than sent to handle 0.
extern "C" long long cordial_textbox_handle() {
    return g_textbox_handle.load(std::memory_order_acquire);
}

extern "C" unsigned cordial_textbox_generation() {
    return g_textbox_generation.load(std::memory_order_acquire);
}

extern "C" unsigned cordial_textbox_property_generation() {
    return g_textbox_property_generation.load(std::memory_order_acquire);
}

/// Called from `onLuaTextBoxPropertyChangedCallback` below. It arrives on an
/// engine worker thread, so it only bumps the counter: no GTK call, no re-read
/// of the box's geometry, no lock. Cordial's pump re-reads later.
extern "C" void cordial_textbox_property_changed() {
    cordial_logf(CORDIAL_LOG_TRACE, "input::text", "textbox property changed, generation now %u",
            g_textbox_property_generation.load(std::memory_order_relaxed) + 1);
    g_textbox_property_generation.fetch_add(1, std::memory_order_acq_rel);
}

/// Called from `onLuaTextBoxChangedCallback` below, and from devctl's
/// `enginetext` verb, the only way to exercise the consumer without a signed-in
/// session. It arrives on an engine worker thread, so it only stores and bumps
/// a counter; the GTK widget is updated on Cordial's pump.
extern "C" void cordial_textbox_engine_text_changed(const char* utf8) {
    {
        std::lock_guard<std::mutex> lock(g_textbox_mutex);
        g_engine_text = utf8 ? utf8 : "";
        g_engine_text_focus_generation =
            g_textbox_generation.load(std::memory_order_acquire);
    }
    // Length only: this is as often a password box as a search bar.
    cordial_logf(CORDIAL_LOG_TRACE, "input::text", "engine text arrived, %zu bytes",
            utf8 ? strlen(utf8) : 0);
    g_engine_text_generation.fetch_add(1, std::memory_order_acq_rel);
}

extern "C" unsigned cordial_textbox_engine_text_generation() {
    return g_engine_text_generation.load(std::memory_order_acquire);
}

/// Copy the engine's last pushed text into `buf` and report the focus
/// generation it arrived under through `*focus_generation`. Returns the full
/// byte length, which may exceed `n - 1`: the caller retries with a bigger
/// buffer rather than this truncating a box's contents silently.
extern "C" int cordial_textbox_engine_text(char* buf, int n,
                                           unsigned* focus_generation) {
    std::lock_guard<std::mutex> lock(g_textbox_mutex);
    if (focus_generation) *focus_generation = g_engine_text_focus_generation;
    const int full = static_cast<int>(g_engine_text.size());
    if (buf && n > 0) {
        const int len = full > n - 1 ? n - 1 : full;
        memcpy(buf, g_engine_text.data(), static_cast<size_t>(len));
        buf[len] = '\0';
    }
    return full;
}

/// Copy the focused box's spec into `*out`. Returns 1 when one is known, else 0
/// with `*out` left untouched. Do not style anything from a 0: a zeroed box
/// would look like a real one at (0, 0) sized 0x0.
extern "C" int cordial_textbox_info(CordialTextBoxInfo* out) {
    if (!out) return 0;
    std::lock_guard<std::mutex> lock(g_textbox_mutex);
    if (!g_textbox_info_known) return 0;
    *out = g_textbox_info;
    return 1;
}

/// Test seam: publish a focused box built here, from the fifteen values in the
/// order `NativeTextBoxInfo.<init>` takes them. Handing a Rust-built struct to
/// `cordial_textbox_focused` would only test `memcpy`; naming the members on
/// both sides is what makes the two layouts have to agree.
extern "C" void cordial_textbox_test_focus(long long handle, const char* text,
                                           float s0, float s1, float s2, float s3,
                                           float s4, int s5, int s6, int s7, int s8,
                                           int s9, int s10, int s11, int s12, int s13,
                                           int s14) {
    CordialTextBoxInfo info{};
    info.x = s0;
    info.y = s1;
    info.width = s2;
    info.height = s3;
    info.font_size = s4;
    info.multiline = s5;
    info.x_alignment = s6;
    info.y_alignment = s7;
    info.text_color = s8;
    info.font = s9;
    info.text_input_type = s10;
    info.return_key_type = s11;
    info.manual_focus_release = s12;
    info.text_wrapped = s13;
    info.z14 = s14;
    cordial_textbox_focused(handle, text, &info);
}

/// Copy as much of the focused box's contents as fits into `buf`. Returns their
/// full length in bytes, so a caller given less can ask again with room.
extern "C" int cordial_textbox_text(char* buf, int n) {
    if (!buf || n <= 0) return 0;
    std::lock_guard<std::mutex> lock(g_textbox_mutex);
    const int full = static_cast<int>(g_textbox_text.size());
    const int len = full > n - 1 ? n - 1 : full;
    memcpy(buf, g_textbox_text.data(), static_cast<size_t>(len));
    buf[len] = '\0';
    return full;
}
