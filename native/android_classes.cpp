// The Java side of Cordial's framework layer.
//
// Roblox's native code calls out to Java for everything the platform is supposed
// to answer. libjnivm hands it stub classes by default, which return null, and
// each class implemented here replaces one of those nulls. The engine only
// reaches further once it gets a non-null answer, so `--dump-classes` shows the
// surface one class at a time. See docs/analysis/observed-java-surface.md.

#include <jnivm.h>
#include "quote_interface.h"
#include "host_locale.h"
#include "cordial_log.h"

#include <cerrno>
#include <cstdio>
#include <sys/stat.h>
#include <unistd.h>
#include <atomic>
#include <chrono>
#include <cctype>
#include <cstdint>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <vector>
#include <memory>

/// Set when the engine reports `gameDidLeave`; taken by `game_launch::tick`.
static std::atomic<bool> g_game_left{false};
extern "C" int cordial_take_game_left() { return g_game_left.exchange(false, std::memory_order_acq_rel) ? 1 : 0; }

// ------------------------------------------------------- focused text box
//
// Which text box the engine has focus in, learned from
// `NativeGLJavaInterface::showKeyboard` and needed by `nativePassText`. Written
// from the engine's thread, read from the input thread when a key is
// dispatched, so it is guarded.

/// The `NativeTextBoxInfo` the engine built for the box it is focusing, in the
/// order its constructor takes its arguments: `(FFFFFZIIIIIIZZZ)`.
///
/// The engine does not draw a focused TextBox's contents on Android: a
/// transparent `EditText` over the GL surface paints them, and Cordial's editor
/// needs this spec to do the same.
///
/// The APK strips parameter names, so the slot names come from mocktail's
/// `<init>` hook (`src/jnivm/jnivm.cc`, Apache-2.0) plus captures on the Login
/// screen. A build that renumbers the constructor would make both wrong
/// together. Slots 3 and 4 as height then font size is INFERRED. `z14` is
/// unnamed, likeliest `editable`. Evidence: docs/analysis/log-text-entry.md.
///
/// `CORDIAL_TEXTBOX_FONT_SLOT` (`font_slot` in
/// `crates/cordial-runtime/src/android/editor_font.rs`) overrides the font slot,
/// default 9.
///
/// When a slot is settled, rename it here and in `RawTextBoxInfo` in
/// `crates/cordial-linker-sys/src/game_activity/text.rs` together. A wrong name
/// is worse than none, because it would be believed.
struct CordialTextBoxInfo {
    float x, y, width, height, font_size;
    // The four `Z` slots are widened to `int` rather than kept as `jboolean`:
    // this struct is mirrored field for field in Rust, and a one-byte member
    // between four-byte ones invites a padding mistake.
    int multiline;
    // Slot order follows mocktail's `NativeTextBoxInfo` constructor. The ordinal
    // meanings do not come from there: `Enum.TextYAlignment` is `Top` = 0,
    // `Center` = 1, `Bottom` = 2, and `Enum.TextXAlignment` is `Left` = 0,
    // `Right` = 1, `Center` = 2, which is not alphabetical order. Sources on
    // `RawTextBoxInfo::x_alignment` in
    // `crates/cordial-linker-sys/src/game_activity/text.rs`.
    int x_alignment, y_alignment;
    int text_color;
    // Slots 9-11, named from the same constructor order as the two alignments.
    int font, text_input_type, return_key_type;
    int manual_focus_release, text_wrapped, z14;
};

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
    }
    g_textbox_handle.store(handle, std::memory_order_release);
    g_textbox_generation.fetch_add(1, std::memory_order_acq_rel);
}

extern "C" void cordial_textbox_blurred() {
    cordial_logf(CORDIAL_LOG_TRACE, "input::text", "textbox blurred");
    {
        // The spec goes with the focus. A caller that kept drawing an editor
        // from the last known geometry would leave one over an unfocused box.
        std::lock_guard<std::mutex> lock(g_textbox_mutex);
        g_textbox_info_known = false;
    }
    g_textbox_handle.store(0, std::memory_order_release);
    g_textbox_generation.fetch_add(1, std::memory_order_acq_rel);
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

/// How many times the engine has said a place finished loading, and which one.
///
/// `NativeGLJavaInterface::gameLoadedCallback` and `NativeHelper::onGameLoaded`
/// both report it and both bump this counter, so the join watchdog need not know
/// which build calls which.
static std::atomic<unsigned> g_games_loaded{0};
static std::atomic<long long> g_last_place{0};

extern "C" void cordial_note_game_loaded(long long place_id) {
    g_games_loaded.fetch_add(1, std::memory_order_release);
    g_last_place.store(place_id, std::memory_order_release);
}

extern "C" unsigned cordial_games_loaded(void) {
    return g_games_loaded.load(std::memory_order_acquire);
}

/// How many times the app shell's own DataModel (place 0) has loaded, once per
/// start of the Lua app. Bumped by `NativeHelper::onGameLoaded` alone, because
/// the engine makes both callbacks for one load and this one has to be a count
/// of starts. `deeplink.rs` holds a link until the last of them.
static std::atomic<unsigned> g_app_loads{0};

extern "C" void cordial_note_app_loaded(void) {
    g_app_loads.fetch_add(1, std::memory_order_release);
}

extern "C" unsigned cordial_app_loads(void) {
    return g_app_loads.load(std::memory_order_acquire);
}

/// How many times the engine has said an experience is starting, which is
/// earlier than a load: it follows a press of Play by a moment and comes before
/// the new DataModel's surface and its first frame. Counted for
/// `input::NewGameSeed`, which wants to start offering input as soon as the new
/// DataModel exists rather than once it has already decided what the movement
/// controls are (#29).
static std::atomic<unsigned> g_experience_starts{0};

/// Whether the last experience announcement was a start and not a stop, which is
/// what holds the screen on (`wayland/idle.rs`). A flag and not a pair of
/// counts, so an unmatched announcement cannot leave it stuck.
static std::atomic<bool> g_in_experience{false};

extern "C" void cordial_note_experience_start(void) {
    g_experience_starts.fetch_add(1, std::memory_order_release);
    g_in_experience.store(true, std::memory_order_release);
}

extern "C" void cordial_note_experience_stop(void) {
    g_in_experience.store(false, std::memory_order_release);
}

extern "C" bool cordial_in_experience(void) {
    return g_in_experience.load(std::memory_order_acquire);
}

extern "C" unsigned cordial_experience_starts(void) {
    return g_experience_starts.load(std::memory_order_acquire);
}

/// Whether the engine has announced `Home` as ready. The startup freeze (#92)
/// depends on whether `postClientSettingsLoadedInitialization3` lands before or
/// after the render job's first step, about 30 ms after this announcement, so
/// the post can be held until then.
static std::atomic<unsigned> g_home_ready{0};

extern "C" void cordial_note_home_ready(void) {
    g_home_ready.fetch_add(1, std::memory_order_release);
}

extern "C" unsigned cordial_home_ready(void) {
    return g_home_ready.load(std::memory_order_acquire);
}

/// How many times the engine has reported `HOME_PAGE_INTERACTIVE`, later than
/// `APP_READY Home`. The late post-settings call is held until this on a slow
/// network: posting while startup HTTP is outstanding wedges the render thread,
/// at Home + 80 ms still 1 or 2 presents in a minute (ADR-076).
static std::atomic<unsigned> g_home_interactive{0};

extern "C" void cordial_note_home_interactive(void) {
    g_home_interactive.fetch_add(1, std::memory_order_release);
}

extern "C" unsigned cordial_home_interactive(void) {
    return g_home_interactive.load(std::memory_order_acquire);
}

/// How many times the engine has said its flag load failed. Without a usable
/// flag cache it answers Cordial's bootstrap with `onFlagsFailed`; with one it
/// answers `onFlagsLoaded` and starts its Lua app at the first `onStart`,
/// without waiting for the post-settings call. `CORDIAL_POST_AFTER_HOME_MS`
/// has to know which (#92).
static std::atomic<unsigned> g_flags_failed{0};

extern "C" void cordial_note_flags_failed(void) {
    g_flags_failed.fetch_add(1, std::memory_order_release);
}

extern "C" unsigned cordial_flags_failed(void) {
    return g_flags_failed.load(std::memory_order_acquire);
}

extern "C" long long cordial_last_place(void) {
    return g_last_place.load(std::memory_order_acquire);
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

namespace cordial {

using jnivm::Class;
using jnivm::ENV;
using jnivm::Object;
using String = jnivm::String;

/// libjnivm's `String` derives both `Object` and `std::string`, so a Java string
/// is simply constructed — there is no VM-side allocator to go through.
inline std::shared_ptr<String> str(const char* v) {
    return std::make_shared<String>(std::string(v ? v : ""));
}

/// `java.lang.String.getBytes(String charsetName)`
///
/// libjnivm's `String` lacks it, and the engine calls it on the text-entry path
/// to convert AGDK's `gametextinput/State.text`. Without it every keystroke
/// converts to no bytes.
///
/// The charset is ignored: libjnivm already holds UTF-8, which is all Android's
/// text input asks for. Another charset would need a real conversion.
class StringBridge {
public:
    static std::shared_ptr<jnivm::Array<jbyte>> getBytes(ENV*, Object* self,
                                                         std::shared_ptr<String>) {
        auto* str = dynamic_cast<String*>(self);
        const std::string text = str ? static_cast<const std::string&>(*str) : std::string();
        auto out = std::make_shared<jnivm::Array<jbyte>>(static_cast<jsize>(text.size()));
        if (!text.empty()) {
            memcpy(out->getArray(), text.data(), text.size());
        }
        return out;
    }

    static void Register(ENV* env) {
        auto c = env->GetClass("java/lang/String");
        c->HookInstanceFunction(env, "getBytes", &StringBridge::getBytes);
    }
};

/// `com.roblox.engine.jni.model.DeviceStaticParams`
///
/// The device description Roblox reads once at startup and believes for the rest
/// of the session (spec §4.2's "Roblox thinks you're mobile"). `bionic`'s
/// `__system_property_get` covers the native side, but this object is what the
/// engine consults. It stops reading at the first null.
class DeviceStaticParams : public Object {
public:
    // Field names and types were not guessed. Returning a live object instead of
    // null made Roblox read them, and libjnivm named each one as it did.
    std::shared_ptr<String> osVersion;
    std::shared_ptr<String> deviceName;
    std::shared_ptr<String> appVersion;
    std::shared_ptr<String> manufacturer;
    std::shared_ptr<String> deviceSku;
    std::shared_ptr<String> appBuildVariant;
    std::shared_ptr<String> socModel;
    jboolean cpu64Bit = true;

    static std::shared_ptr<DeviceStaticParams> Create() {
        auto p = std::make_shared<DeviceStaticParams>();
        // Desktop values: claiming to be a particular phone would invite
        // device-specific workarounds that do not apply here.
        //
        // `osVersion` is the exception, a compatibility gate and not a
        // description, matching `DeviceParams` in `init_params.cpp`. With "15"
        // a startup path logged `Mode 6 failed: Android version is too old to
        // activate Vulkan` and never presented. 33 is the API level in
        // `docs/traces/waydroid-roblox-startup.log.gz`.
        p->osVersion       = str("33");
        p->deviceName      = str("Cordial");
        p->manufacturer    = str("Cordial");
        p->deviceSku       = str("cordial");
        p->socModel        = str("cordial");
        p->appBuildVariant = str("release");
        // Left as the client's own version until Cordial reads it from the APK
        // manifest; a wrong value here shows up in telemetry and support threads.
        p->appVersion      = str("");
        p->cpu64Bit        = true;
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<DeviceStaticParams>("com/roblox/engine/jni/model/DeviceStaticParams");
        auto c = env->GetClass("com/roblox/engine/jni/model/DeviceStaticParams");
        c->HookInstance(env, "osVersion", &DeviceStaticParams::osVersion);
        c->HookInstance(env, "deviceName", &DeviceStaticParams::deviceName);
        c->HookInstance(env, "appVersion", &DeviceStaticParams::appVersion);
        c->HookInstance(env, "manufacturer", &DeviceStaticParams::manufacturer);
        c->HookInstance(env, "deviceSku", &DeviceStaticParams::deviceSku);
        c->HookInstance(env, "appBuildVariant", &DeviceStaticParams::appBuildVariant);
        c->HookInstance(env, "socModel", &DeviceStaticParams::socModel);
        c->HookInstance(env, "cpu64Bit", &DeviceStaticParams::cpu64Bit);
    }
};

/// `com.roblox.engine.jni.model.NativeTextBoxInfo`
///
/// The spec for the editor Android lays over the focused text box. See
/// `CordialTextBoxInfo` at the top of this file for the values and what is
/// established about their order.
class NativeTextBoxInfo : public Object {
public:
    /// Held per object because `showKeyboard` is handed the object itself, so
    /// this is exact where the "most recently built" slot is only a guess.
    CordialTextBoxInfo spec{};
    bool spec_known = false;

    // The engine constructs one of these and hands it to `showKeyboard`. An
    // unresolved constructor can also leave a pending exception that later JNI
    // calls on the thread trip over.
    /// **Fifteen arguments, ending in three booleans.** One short and `<init>`
    /// never matches, the engine passes null to `showKeyboard`, and focused text
    /// is invisible until the box loses focus.
    ///
    /// Take the descriptor from a `CORDIAL_JNI_TRACE=1 cargo build`, which prints
    /// the one the engine looked up, not from `--dump-classes`, which shows
    /// libjnivm's receiver convention. Use that trace whenever a hook silently
    /// does nothing.
    static std::shared_ptr<NativeTextBoxInfo> init(
        ENV*, Class*, jfloat f0, jfloat f1, jfloat f2, jfloat f3, jfloat f4,
        jboolean multiline, jint x_alignment, jint y_alignment, jint text_color,
        jint font, jint text_input_type, jint return_key_type,
        jboolean manual_focus_release, jboolean text_wrapped, jboolean z14) {
        auto o = std::make_shared<NativeTextBoxInfo>();
        // Positional, because that is what the constructor is. Every slot but
        // the fifteenth has a name now; see `CordialTextBoxInfo`.
        o->spec = CordialTextBoxInfo{
            f0, f1, f2, f3, f4,
            multiline ? 1 : 0,
            x_alignment, y_alignment, text_color, font, text_input_type,
            return_key_type,
            manual_focus_release ? 1 : 0, text_wrapped ? 1 : 0, z14 ? 1 : 0,
        };
        o->spec_known = true;
        cordial_textbox_last_built(&o->spec);
        return o;
    }

    /// The same constructor with four floats on the end,
    /// `(FFFFFZIIIIIIZZZFFFF)V`, which newer Roblox builds ask for. Without this
    /// hook the spec is null and the editor lands in the fallback bar at the
    /// bottom of the window.
    ///
    /// The four are accepted and not used: the editor insets its own text.
    /// INFERRED: that they are padding. The names `paddingLeft`, `paddingTop`,
    /// `paddingRight` and `paddingBottom` are mocktail's (`jnivm.cc`), not
    /// checked against a trace.
    static std::shared_ptr<NativeTextBoxInfo> init_padded(
        ENV* env, Class* cl, jfloat f0, jfloat f1, jfloat f2, jfloat f3, jfloat f4,
        jboolean multiline, jint x_alignment, jint y_alignment, jint text_color,
        jint font, jint text_input_type, jint return_key_type,
        jboolean manual_focus_release, jboolean text_wrapped, jboolean z14,
        jfloat /*padding_left*/, jfloat /*padding_top*/, jfloat /*padding_right*/,
        jfloat /*padding_bottom*/) {
        return init(env, cl, f0, f1, f2, f3, f4, multiline, x_alignment, y_alignment,
                    text_color, font, text_input_type, return_key_type,
                    manual_focus_release, text_wrapped, z14);
    }

    /// The fourteen-argument form, `(FFFFFZIIIIIIZZ)V`, from before `editable`
    /// existed. mocktail still answers it for older builds. `z14` is false here:
    /// nothing in this form says the box is not editable.
    static std::shared_ptr<NativeTextBoxInfo> init_legacy(
        ENV* env, Class* cl, jfloat f0, jfloat f1, jfloat f2, jfloat f3, jfloat f4,
        jboolean multiline, jint x_alignment, jint y_alignment, jint text_color,
        jint font, jint text_input_type, jint return_key_type,
        jboolean manual_focus_release, jboolean text_wrapped) {
        return init(env, cl, f0, f1, f2, f3, f4, multiline, x_alignment, y_alignment,
                    text_color, font, text_input_type, return_key_type,
                    manual_focus_release, text_wrapped, JNI_FALSE);
    }

    static void Register(ENV* env) {
        env->GetClass<NativeTextBoxInfo>("com/roblox/engine/jni/model/NativeTextBoxInfo");
        auto c = env->GetClass("com/roblox/engine/jni/model/NativeTextBoxInfo");
        c->Hook(env, "<init>", &NativeTextBoxInfo::init);
        c->Hook(env, "<init>", &NativeTextBoxInfo::init_padded);
        c->Hook(env, "<init>", &NativeTextBoxInfo::init_legacy);
    }
};

// ------------------------------------------------------------- who is signed in
//
// The account the mirrors below answer from, and the sinks the DataModel
// notification handler reports a login and a logout through. Without it a
// restored session still lands on the landing page: `PlatformAccountRouter`
// asks these mirrors, not the cookie (docs/design/sign-in.md §9).
//
// Written from whichever thread delivers `DID_LOG_IN` and read from the
// engine's own threads, so it is guarded.
//
// Nothing here prints a username or a user id at any verbosity; see
// `crates/cordial-runtime/src/identity.rs`.

namespace {
std::mutex g_identity_mutex;
bool g_identity_known = false;
jlong g_identity_user_id = 0;
std::string g_identity_username;
std::string g_identity_display_name;
jint g_identity_membership = 0;
bool g_identity_under13 = false;
bool g_identity_subscription = false;

// Atomic rather than under `g_identity_mutex`: the login sink calls back into
// `cordial_identity_publish`, which takes that mutex, so reading the pointer
// under it would deadlock the first time anybody signed in.
std::atomic<void (*)(const char*)> g_identity_login_sink{nullptr};
std::atomic<void (*)()> g_identity_logout_sink{nullptr};

// `APP_READY`, for whoever needs to act once the Lua app shell is up. It fires
// on the engine's thread inside the engine's callback, so the sink
// (`deeplink.rs`) only sets a flag and does its work from the looper thread,
// which every other native call is made from.
std::atomic<void (*)(const char*)> g_app_ready_sink{nullptr};

// The screen last reported with `APP_READY` (`Login`, `ChallengeHybridWebView`,
// `Home`...). `webview.rs` asks which is up when the engine opens a web window,
// because only the screen says what the window is for (#83). Written and read
// on different threads, hence the mutex.
std::mutex g_app_screen_mutex;
std::string g_app_screen;

// App-bridge notifications that need the platform to act rather than merely be
// told. Today that is `OPEN_CAPTCHA_VIEW` alone; the rest are still reports.
std::atomic<void (*)(const char*, const char*)> g_app_bridge_sink{nullptr};
} // namespace

jlong identity_user_id() {
    std::lock_guard<std::mutex> lock(g_identity_mutex);
    return g_identity_user_id;
}

std::string identity_username() {
    std::lock_guard<std::mutex> lock(g_identity_mutex);
    return g_identity_username;
}

/// Falls back to the username, because that is what an account with no display
/// name set actually shows on Roblox. Empty here would render a nameless header
/// for a user who is definitely signed in.
std::string identity_display_name() {
    std::lock_guard<std::mutex> lock(g_identity_mutex);
    return g_identity_display_name.empty() ? g_identity_username : g_identity_display_name;
}

jint identity_membership_type() {
    std::lock_guard<std::mutex> lock(g_identity_mutex);
    return g_identity_membership;
}

bool identity_is_under13() {
    std::lock_guard<std::mutex> lock(g_identity_mutex);
    return g_identity_under13;
}

bool identity_has_subscription() {
    std::lock_guard<std::mutex> lock(g_identity_mutex);
    return g_identity_subscription;
}

/// Whether anybody is signed in at all, for the diagnostics that must not name
/// who. `g_identity_known` rather than a non-zero id, so that the one place
/// that decides what "signed in" means is the publish call.
bool identity_known() {
    std::lock_guard<std::mutex> lock(g_identity_mutex);
    return g_identity_known;
}

/// `CORDIAL_LOG=identity=trace`: name each mirror the engine asks for and
/// whether an identity was known, never the answer. It tells "the engine never
/// asked" from "it asked and routed on something else", which both show as a
/// landing page.
void trace_identity(const char* field) {
    if (!cordial_log_enabled(CORDIAL_LOG_TRACE, "identity")) return;
    cordial_logf(CORDIAL_LOG_TRACE, "identity", "identity asked: %s (%s)", field,
            identity_known() ? "signed in" : "nobody");
}

/// What Cordial answers when the engine asks which platform it is running on.
///
/// It follows the profile's device identity (`CORDIAL_DEVICE_PROFILE`, see
/// `device_identity()` in `native/init_params.cpp`): `roblox-app`, the
/// default, and `android-tablet` answer `Android`, and `pc-windows-11` answers
/// `Windows`, matching the User-Agent and `BuildInfo` model sent with it.
///
/// INFERRED: that `getPlatformName` means `Enum.Platform`. It may mean the
/// user's platform; see docs/analysis/platform-identity.md.
///
/// `CORDIAL_PLATFORM_NAME=<name>` overrides it.
const char* device_platform_name();  // native/init_params.cpp

const char* platform_name() {
    static const std::string v = [] {
        const char* e = getenv("CORDIAL_PLATFORM_NAME");
        return (e && *e) ? std::string(e) : std::string(device_platform_name());
    }();
    return v.c_str();
}

/// `com.roblox.engine.jni.NativeGLJavaInterface`
///
/// The engine's main line back into Java: device parameters, keyboard, screen
/// orientation, purchase prompts, overlays, and the leave/exit notifications.
class NativeGLJavaInterface : public Object {
public:
    /// The static half of the game-loaded announcement; the engine also calls
    /// `NativeHelper::onGameLoaded` (`init_params.cpp`).
    static void gameLoadedCallback(ENV*, Class*, jlong place_id) {
        cordial_logf(CORDIAL_LOG_INFO, "roblox", "gameLoadedCallback: place %lld",
                static_cast<long long>(place_id));
        // Recorded for the join watchdog in `looper::pump`: a join the engine
        // never completes is otherwise invisible, with the window still
        // presenting the previous place.
        cordial_note_game_loaded(static_cast<long long>(place_id));
    }

    static std::shared_ptr<DeviceStaticParams> getDeviceStaticParams(ENV*, Class*) {
        // Returning a live object rather than null is the whole point: Roblox
        // logs and gives up on null, and never reaches the code that would tell
        // us which fields it wants.
        return DeviceStaticParams::Create();
    }

    // The on-screen keyboard, and the engine-to-host half of text entry.
    //
    // The `jlong` is the edited box's handle, the only place the host is told
    // which box has focus: `nativePassText` takes it as its first argument, and
    // text sent for handle 0 goes to the wrong box. The `byte[]` is the box's
    // current contents, which editing has to start from or the first keystroke
    // wipes them. The last argument says where the box is and how it is drawn.
    //
    // Signature is (JZ[BLcom/roblox/engine/jni/model/NativeTextBoxInfo;)V.
    // libjnivm matches on the descriptor derived from the C++ types, so it has
    // to be `Array<jbyte>` and the real class; `Object` would silently never
    // match.
    static void showKeyboard(ENV*, Class*, jlong handle, jboolean,
                             std::shared_ptr<jnivm::Array<jbyte>> current,
                             std::shared_ptr<NativeTextBoxInfo> info) {
        std::string text;
        if (current) {
            for (jsize i = 0; i < current->getSize(); i++) {
                jbyte b = (*current)[i];
                if (b == 0) break;
                text.push_back(static_cast<char>(b));
            }
        }
        // The object names the box the engine means. A null falls back to the
        // last one constructed, or an unmatched hook here would look like a box
        // with no spec.
        const CordialTextBoxInfo* spec =
            (info && info->spec_known) ? &info->spec : nullptr;
        // A null object means the engine had nothing to give; an object with an
        // unknown spec means our `<init>` hook never matched.
        cordial_logf(CORDIAL_LOG_TRACE, "input::text", "showKeyboard: info=%s spec_known=%s",
                info ? "object" : "NULL",
                info ? (info->spec_known ? "true" : "false") : "n/a");
        cordial_textbox_focused(handle, text.c_str(), spec);
    }
    static void hideKeyboard(ENV*, Class*) { cordial_textbox_blurred(); }

    // In-app purchases go through Google Play Billing, which does not exist here.
    // Do nothing: pretending a purchase flow started would leave the engine
    // waiting for a result that never arrives.
    static void promptNativePurchase(ENV*, Class*, jlong, std::shared_ptr<String>,
                                     std::shared_ptr<String>) {}
    static void promptNativePurchaseShort(ENV*, Class*, jlong, std::shared_ptr<String>) {}
    static void promptNativePurchaseWithPayload(ENV*, Class*, jlong, std::shared_ptr<String>,
                                                std::shared_ptr<String>) {}

    static void exitGameWithError(ENV*, Class*, jint code) {
        cordial_logf(CORDIAL_LOG_WARN, "roblox", "exitGameWithError(%d)", code);
    }
    static void gameDidLeave(ENV*, Class*) {
        // Where a plugin `onLeave` event or "close on leaving" would hook in
        // (spec §9a). Neither is built.
        cordial_logf(CORDIAL_LOG_INFO, "roblox", "gameDidLeave");
        // On Android this reaches `ExperienceSession`, whose ending gives the
        // app half its surface back. Under --app-bridge `game_launch::tick`
        // plays that part, from the looper, when it sees this flag.
        g_game_left.store(true, std::memory_order_release);
    }
    static void onAppShellReloadNeeded(ENV*, Class*) {}

    // The engine notifies Java when the focused Lua text box's text or
    // properties change, and Cordial's editor (`host_window.rs`'s text overlay)
    // stands in for Android's `EditText` (docs/analysis/log-text-entry.md).
    //
    // Without the text callback a chat box keeps what Enter already sent and the
    // next keystroke sends it again. It arrives on an engine worker thread where
    // no GTK call is allowed, so it only carries the string across; the echo
    // guard, whose edit wins and the caret are in `input::apply_engine_text`.
    //
    // Idea, not code, from mocktail's
    // `RobloxTextEditor::ReplaceFocusedTextFromEngine` (Apache-2.0): treat this
    // callback as authoritative and recognise the engine echoing Cordial's text.
    static void onLuaTextBoxChangedCallback(ENV*, Class*, std::shared_ptr<String> text) {
        cordial_textbox_engine_text_changed(text ? text->c_str() : "");
    }
    // Arrives on an engine job-pool thread (`RBX Worker A`), not on GTK's main
    // loop or `Main`, so it only bumps an atomic. The re-read happens on
    // Cordial's pump, the only thread that may call into GTK.
    static void onLuaTextBoxPropertyChangedCallback(ENV*, Class*) {
        cordial_textbox_property_changed();
    }
    static void listenToMotionEvents(ENV*, Class*, std::shared_ptr<String>) {}
    static void screenOrientationChanged(ENV*, Class*, jint) {}

    // ------------------------------------------------------------ web views
    //
    // Marketplace, Profile, Friends, Communities, Create and most links are web
    // content on Android, and these three calls are how the engine asks for them
    // on this build's transport; `android.webkit.WebView` is not the boundary to
    // implement (docs/analysis/webview-surface.md). All three log, so "does
    // nothing" can be told from "was never asked".

    /// Urls here can carry a single-use authentication ticket in their query, and
    /// `.ROBLOSECURITY` travels the adjacent cookie path. Diagnostics print
    /// scheme, host and path only; truncating would still leak part of a token.
    static std::string url_without_query(const std::string& url) {
        auto cut = url.find_first_of("?#");
        if (cut == std::string::npos) return url;
        std::string out = url.substr(0, cut);
        out += (url[cut] == '?') ? "?<query elided>" : "#<fragment elided>";
        return out;
    }

    /// The engine asking the platform to put a web page on screen: url, title.
    /// Corresponds to `BrowserService::openNativeOverlay` on the engine side,
    /// which logs the same two arguments as `openWebView_`.
    static void openNativeOverlay(ENV*, Class*, std::shared_ptr<String> url,
                                  std::shared_ptr<String> title) {
        cordial_logf(CORDIAL_LOG_WARN, "webview",
                "web view requested, and Cordial has none: %s (title: %s)",
                url ? url_without_query(*url).c_str() : "(null)",
                title ? title->c_str() : "");
    }

    /// `(String type, String data)` on both: how the engine tells the platform
    /// that app state changed (`APP_READY`, `PURCHASE_ROBUX` and the rest).
    ///
    /// Most are only logged, since which type leads where is decided in Roblox's
    /// Java and not established here. They must still resolve, or the pending
    /// exception trips the next JNI call on the thread.
    ///
    /// **`OPEN_CAPTCHA_VIEW` is acted on, and its payload is never printed.** It
    /// asks for the sign-in security check and carries the username, email or
    /// phone number. Dropping it stops sign-in there (#83).
    static void onAppBridgeNotification(ENV*, Class*, std::shared_ptr<String> type,
                                        std::shared_ptr<String> data) {
        dispatchAppBridge(type ? static_cast<const std::string&>(*type) : std::string(),
                          data ? static_cast<const std::string&>(*data) : std::string());
    }

    /// The body of the hook above, split out so `cordial_app_bridge_test_fire`
    /// can run exactly this path without a JNI call to carry the arguments.
    static void dispatchAppBridge(const std::string& kind, const std::string& payload) {
        if (kind == "OPEN_CAPTCHA_VIEW") {
            cordial_logf(CORDIAL_LOG_INFO, "roblox", "app bridge: OPEN_CAPTCHA_VIEW <payload elided, %zu bytes>",
                    payload.size());
            if (auto* sink = g_app_bridge_sink.load(std::memory_order_acquire)) {
                sink(kind.c_str(), payload.c_str());
            } else {
                cordial_logf(CORDIAL_LOG_WARN, "roblox",
                        "app bridge: nothing is listening for OPEN_CAPTCHA_VIEW, so the "
                        "security check cannot be shown");
            }
            return;
        }
        // Sized, not printed: which types carry a link, an account or typed text is
        // not established, and "Record a detailed log" puts this line in a file
        // people attach to issues.
        cordial_logf(CORDIAL_LOG_DEBUG, "roblox", "app bridge: %s <%zu bytes>", kind.c_str(), payload.size());
    }

    /// The one notification Cordial acts on rather than only prints.
    ///
    /// `DID_LOG_IN` carries what `NativeUserJavaInterface` and `StartAppParams`
    /// want (`username`, `userId`, `displayName`, `membershipType`, `isUnder13`,
    /// `hasRobloxSubscription`, `countryCode`), and keeping it lets the next
    /// launch open on Home. Never print the payload (docs/design/sign-in.md).
    ///
    /// INFERRED: `DID_SIGN_UP` and `DID_SWITCH_ACCOUNT` carry the same. Neither
    /// has been seen, and the parse stores nothing if the shape differs.
    ///
    /// `LUA_UNAUTHORIZED_LOG_OUT` clears like `DID_LOG_OUT`: the server no longer
    /// honours the session.
    static void onDataModelNotificationCallback(ENV*, Class*, std::shared_ptr<String> type,
                                                std::shared_ptr<String> data) {
        const std::string kind = type ? static_cast<const std::string&>(*type) : std::string();
        const std::string payload = data ? static_cast<const std::string&>(*data) : std::string();

        const bool login = kind == "DID_LOG_IN" || kind == "DID_SIGN_UP"
                        || kind == "DID_SWITCH_ACCOUNT";
        const bool logout = kind == "DID_LOG_OUT" || kind == "LUA_UNAUTHORIZED_LOG_OUT";

        if (login) {
            // The payload is a username, a display name and a user id — a real
            // person — so its size is reported and its content is not. This
            // used to be printed whole, which is the leak this line replaces.
            cordial_logf(CORDIAL_LOG_DEBUG, "roblox", "datamodel notification: %s <identity elided, %zu bytes>",
                    kind.c_str(), payload.size());
            if (auto* sink = g_identity_login_sink.load(std::memory_order_acquire)) {
                sink(payload.c_str());
            }
            return;
        }
        if (logout) {
            cordial_logf(CORDIAL_LOG_DEBUG, "roblox", "datamodel notification: %s", kind.c_str());
            if (auto* sink = g_identity_logout_sink.load(std::memory_order_acquire)) {
                sink();
            }
            return;
        }
        // `APP_READY` names a screen. Any other payload is sized, for the reason
        // `dispatchAppBridge` gives.
        if (kind == "APP_READY") {
            cordial_logf(CORDIAL_LOG_DEBUG, "roblox", "datamodel notification: APP_READY %s", payload.c_str());
        } else {
            cordial_logf(CORDIAL_LOG_DEBUG, "roblox", "datamodel notification: %s <%zu bytes>",
                    type ? kind.c_str() : "(null)", payload.size());
        }

        if (kind == "APP_READY") {
            {
                std::lock_guard<std::mutex> lock(g_app_screen_mutex);
                g_app_screen = payload;
            }
            if (auto* sink = g_app_ready_sink.load(std::memory_order_acquire)) {
                sink(payload.c_str());
            }
        }
        if (kind == "HOME_PAGE_INTERACTIVE") {
            cordial_note_home_interactive();
        }
    }

    /// A request despite the name: Android answers later by calling
    /// `NativeGLInterface.setWebviewUserAgent(String)`.
    ///
    /// Deliberately unanswered. The truthful answer is the agent of the web view
    /// that will show the page, which is not known here, and any other string
    /// would tell the engine one thing and Roblox's servers another. The engine
    /// keeps the agent from `InitParams.userAgent`.
    static void getWebViewUserAgent(ENV*, Class*) {
        cordial_logf(CORDIAL_LOG_INFO, "webview",
                "web view user agent requested; unanswered, because "
                "there is no web view to ask (see docs/analysis/webview-surface.md)");
    }

    static void Register(ENV* env) {
        env->GetClass<NativeGLJavaInterface>("com/roblox/engine/jni/NativeGLJavaInterface");
        auto c = env->GetClass("com/roblox/engine/jni/NativeGLJavaInterface");
        c->Hook(env, "gameLoadedCallback", &NativeGLJavaInterface::gameLoadedCallback);
        c->Hook(env, "getDeviceStaticParams", &NativeGLJavaInterface::getDeviceStaticParams);
        c->Hook(env, "showKeyboard", &NativeGLJavaInterface::showKeyboard);
        c->Hook(env, "hideKeyboard", &NativeGLJavaInterface::hideKeyboard);
        c->Hook(env, "promptNativePurchase", &NativeGLJavaInterface::promptNativePurchase);
        c->Hook(env, "promptNativePurchaseWithPayload",
                &NativeGLJavaInterface::promptNativePurchaseWithPayload);
        c->Hook(env, "exitGameWithError", &NativeGLJavaInterface::exitGameWithError);
        c->Hook(env, "gameDidLeave", &NativeGLJavaInterface::gameDidLeave);
        c->Hook(env, "onAppShellReloadNeeded", &NativeGLJavaInterface::onAppShellReloadNeeded);
        c->Hook(env, "onLuaTextBoxChangedCallback",
                &NativeGLJavaInterface::onLuaTextBoxChangedCallback);
        c->Hook(env, "onLuaTextBoxPropertyChangedCallback",
                &NativeGLJavaInterface::onLuaTextBoxPropertyChangedCallback);
        c->Hook(env, "listenToMotionEvents", &NativeGLJavaInterface::listenToMotionEvents);
        c->Hook(env, "screenOrientationChanged",
                &NativeGLJavaInterface::screenOrientationChanged);
        c->Hook(env, "openNativeOverlay", &NativeGLJavaInterface::openNativeOverlay);
        c->Hook(env, "onAppBridgeNotification",
                &NativeGLJavaInterface::onAppBridgeNotification);
        c->Hook(env, "onDataModelNotificationCallback",
                &NativeGLJavaInterface::onDataModelNotificationCallback);
        c->Hook(env, "getWebViewUserAgent", &NativeGLJavaInterface::getWebViewUserAgent);
    }
};

/// `com.roblox.engine.jni.locale.NativeLocaleJavaInterface`
///
/// Roblox distinguishes the system's locale, the account's and the current
/// experience's. Only the first is Cordial's to answer; the other two mirror it
/// until auth exists.
class NativeLocaleJavaInterface : public Object {
public:
    static std::shared_ptr<String> systemLocale() {
        // Lower case throughout, unlike `java.util.Locale`: `en_ca`.
        std::string tag = host_locale().tag();
        for (auto& ch : tag) {
            ch = static_cast<char>(tolower(static_cast<unsigned char>(ch)));
        }
        return str(tag.c_str());
    }

    static std::shared_ptr<String> getLocale(ENV*, Class*) { return systemLocale(); }
    static std::shared_ptr<String> getRobloxLocale(ENV*, Class*) { return systemLocale(); }
    static std::shared_ptr<String> getGameLocale(ENV*, Class*) { return systemLocale(); }

    static void Register(ENV* env) {
        env->GetClass<NativeLocaleJavaInterface>(
            "com/roblox/engine/jni/locale/NativeLocaleJavaInterface");
        auto c = env->GetClass("com/roblox/engine/jni/locale/NativeLocaleJavaInterface");
        c->Hook(env, "getLocale", &NativeLocaleJavaInterface::getLocale);
        c->Hook(env, "getRobloxLocale", &NativeLocaleJavaInterface::getRobloxLocale);
        c->Hook(env, "getGameLocale", &NativeLocaleJavaInterface::getGameLocale);
    }
};

/// The desktop's dark/light preference, defined in `init_params.cpp`.
jint ui_mode_night_bits();

/// `com.roblox.universalapp.systemtheme.SystemThemeProtocol`
///
/// Without this class Roblox hides the Mode and theme rows of Device Preferences
/// (#128). The engine finds it through `ClassLoader.loadClass`, not `FindClass`.
///
/// The int is `Enum.SystemThemeValue` (public API dump): error 0, light 1,
/// dark 2, systemLight 3, systemDark 4. The `system` pair, because this is the
/// desktop's preference and not a choice made inside Roblox.
class SystemThemeProtocol : public Object {
public:
    static jboolean isSystemThemeAvailable(ENV*, Class*) {
        trace_identity("isSystemThemeAvailable");
        return true;
    }
    static jint getSystemTheme(ENV*, Class*) {
        trace_identity("getSystemTheme");
        return ui_mode_night_bits() == 0x20 ? 4 : 3;
    }

    static void Register(ENV* env) {
        const char* name = "com/roblox/universalapp/systemtheme/SystemThemeProtocol";
        auto c = env->GetClass<SystemThemeProtocol>(name);
        c->Hook(env, "isSystemThemeAvailable", &SystemThemeProtocol::isSystemThemeAvailable);
        c->Hook(env, "getSystemTheme", &SystemThemeProtocol::getSystemTheme);
    }
};

/// `com.roblox.engine.jni.user.NativeUserJavaInterface`
///
/// Who is signed in, from the identity above, or nobody until a login.
/// **Do not improve on the signed-out answers:** a fabricated user id would
/// reach telemetry as real and claim an account Cordial holds no cookie for.
class NativeUserJavaInterface : public Object {
public:
    static jlong getUserId(ENV*, Class*) {
        trace_identity("getUserId");
        return identity_user_id();
    }
    static jboolean getIsUnder13(ENV*, Class*) {
        // Mirrors account state; it is not the age gate, which Roblox enforces
        // server-side. So signed out answers false, since true would only
        // degrade the client, and signed in it is what `DID_LOG_IN` said.
        trace_identity("getIsUnder13");
        return identity_is_under13();
    }
    static jint getMembershipType(ENV*, Class*) {
        trace_identity("getMembershipType");
        return identity_membership_type();
    }
    static jboolean getHasRobloxSubscription(ENV*, Class*) {
        trace_identity("getHasRobloxSubscription");
        return identity_has_subscription();
    }
    static std::shared_ptr<String> getUsername(ENV*, Class*) {
        trace_identity("getUsername");
        return str(identity_username().c_str());
    }
    static std::shared_ptr<String> getDisplayName(ENV*, Class*) {
        trace_identity("getDisplayName");
        return str(identity_display_name().c_str());
    }
    static std::shared_ptr<String> getAlternateName(ENV*, Class*) {
        // Empty even when signed in: `DID_LOG_IN` carries no alternate name, and
        // echoing the username would tell the engine one exists.
        return str("");
    }
    static std::shared_ptr<String> getPlatformName(ENV*, Class*) {
        trace_identity("getPlatformName");
        return str(platform_name());
    }
    static std::shared_ptr<String> getTheme(ENV*, Class*) { return str("Dark"); }

    static void Register(ENV* env) {
        env->GetClass<NativeUserJavaInterface>("com/roblox/engine/jni/user/NativeUserJavaInterface");
        auto c = env->GetClass("com/roblox/engine/jni/user/NativeUserJavaInterface");
        c->Hook(env, "getUserId", &NativeUserJavaInterface::getUserId);
        c->Hook(env, "getIsUnder13", &NativeUserJavaInterface::getIsUnder13);
        c->Hook(env, "getUsername", &NativeUserJavaInterface::getUsername);
        c->Hook(env, "getDisplayName", &NativeUserJavaInterface::getDisplayName);
        c->Hook(env, "getAlternateName", &NativeUserJavaInterface::getAlternateName);
        c->Hook(env, "getPlatformName", &NativeUserJavaInterface::getPlatformName);
        c->Hook(env, "getMembershipType", &NativeUserJavaInterface::getMembershipType);
        c->Hook(env, "getHasRobloxSubscription", &NativeUserJavaInterface::getHasRobloxSubscription);
        c->Hook(env, "getTheme", &NativeUserJavaInterface::getTheme);
    }
};

/// `com.roblox.universalapp.logging.LoggingProtocol`
class LoggingProtocol : public Object {
public:
    /// Milliseconds since the process started. Roblox timestamps its own log
    /// lines against this, so a constant would make every duration zero.
    static jlong getProcessTimestamp(ENV*, Class*) {
        static const auto start = std::chrono::steady_clock::now();
        auto now = std::chrono::steady_clock::now();
        return std::chrono::duration_cast<std::chrono::milliseconds>(now - start).count();
    }

    static void Register(ENV* env) {
        env->GetClass<LoggingProtocol>("com/roblox/universalapp/logging/LoggingProtocol");
        auto c = env->GetClass("com/roblox/universalapp/logging/LoggingProtocol");
        c->Hook(env, "getProcessTimestamp", &LoggingProtocol::getProcessTimestamp);
    }
};

/// The directory Roblox may write to, per instance: two instances that never
/// share a files directory can never share a session
/// (docs/design/instances-and-launch.md §4).
///
/// Set from Rust, the only side that knows the active profile. Empty until
/// `cordial_set_files_dir` runs.
std::string g_files_dir;

const char* files_dir() {
    static const std::string dir = [] {
        if (const char* override = getenv("CORDIAL_FILES_DIR")) {
            return std::string(override);
        }
        // What Rust passed to `nativeSetFilesDirectory`, when it has.
        if (!g_files_dir.empty()) {
            return g_files_dir;
        }
        std::string base;
        if (const char* xdg = getenv("XDG_DATA_HOME")) {
            base = xdg;
        } else if (const char* home = getenv("HOME")) {
            base = std::string(home) + "/.local/share";
        } else {
            base = "/tmp";
        }
        // Pre-ADR-012 layout, a last resort for a caller that runs before the
        // setter. Anything reaching it is answering about a directory the client
        // is not using.
        auto path = base + "/cordial/instances/default/data";
        // Roblox assumes the directory exists; on Android the platform made it.
        std::string acc;
        for (size_t i = 1; i <= path.size(); i++) {
            if (i == path.size() || path[i] == '/') {
                acc = path.substr(0, i);
                mkdir(acc.c_str(), 0700);
            }
        }
        return path;
    }();
    return dir.c_str();
}

/// Tell the framework layer which files directory the active profile uses
/// (`cordial/profiles/<name>/`, ADR-012).
///
/// **`files_dir()` latches on first use**, so this has to run before anything
/// asks. Rust calls it beside `nativeSetFilesDirectory` with the same value.
extern "C" void cordial_set_files_dir(const char* dir) {
    g_files_dir = dir ? dir : "";
}

/// `com.roblox.engine.jni.reporter.SessionReporterJavaInterface`
///
/// Crash and session telemetry. The reporting entry points are deliberately
/// inert, since Cordial will not forward a user's data to analytics for them,
/// but `getFilesDir` must answer: the engine uses it for real storage.
class SessionReporterJavaInterface : public Object {
public:
    static std::shared_ptr<String> getFilesDir(ENV*, Class*) { return str(files_dir()); }
    static std::shared_ptr<String> getAppVersion(ENV*, Class*) { return str(""); }
    static std::shared_ptr<String> getLastLoggedInUser(ENV*, Class*) { return str(""); }
    static std::shared_ptr<String> getLastLoggedInUserId(ENV*, Class*) { return str(""); }

    static void sendSessionReport(ENV*, Class*, std::shared_ptr<String>, std::shared_ptr<String>) {
        // Inert on purpose. See the class comment.
    }
    static void setEventTrackingGoogleAnalytics(ENV*, Class*, std::shared_ptr<String>,
                                                std::shared_ptr<String>,
                                                std::shared_ptr<String>, jlong) {
        // Likewise.
    }

    static void Register(ENV* env) {
        env->GetClass<SessionReporterJavaInterface>(
            "com/roblox/engine/jni/reporter/SessionReporterJavaInterface");
        auto c = env->GetClass("com/roblox/engine/jni/reporter/SessionReporterJavaInterface");
        c->Hook(env, "getFilesDir", &SessionReporterJavaInterface::getFilesDir);
        c->Hook(env, "getAppVersion", &SessionReporterJavaInterface::getAppVersion);
        c->Hook(env, "getLastLoggedInUser", &SessionReporterJavaInterface::getLastLoggedInUser);
        c->Hook(env, "getLastLoggedInUserId", &SessionReporterJavaInterface::getLastLoggedInUserId);
        c->Hook(env, "sendSessionReport", &SessionReporterJavaInterface::sendSessionReport);
        c->Hook(env, "setEventTrackingGoogleAnalytics",
                &SessionReporterJavaInterface::setEventTrackingGoogleAnalytics);
    }
};

/// `com.roblox.engine.jni.video.VideoCodecCapability`
class VideoCodecCapability : public Object {
public:
    static void Register(ENV* env) {
        env->GetClass<VideoCodecCapability>("com/roblox/engine/jni/video/VideoCodecCapability");
    }
};

/// `com.roblox.engine.jni.video.MediaCodecInfoUtils`
///
/// Cordial has no MediaCodec (`libmediandk` is stubbed), so it reports no video
/// codecs: claiming one would fail later, inside video playback.
class MediaCodecInfoUtils : public Object {
public:
    static std::shared_ptr<jnivm::Array<VideoCodecCapability>> getVideoCodecs(ENV*, Class*) {
        return std::make_shared<jnivm::Array<VideoCodecCapability>>(0);
    }
    static jboolean hevcHardwareEncodingSupported(ENV*, Class*, jint, jint, jint) {
        return false;
    }

    static void Register(ENV* env) {
        env->GetClass<MediaCodecInfoUtils>("com/roblox/engine/jni/video/MediaCodecInfoUtils");
        auto c = env->GetClass("com/roblox/engine/jni/video/MediaCodecInfoUtils");
        c->Hook(env, "getVideoCodecs", &MediaCodecInfoUtils::getVideoCodecs);
        c->Hook(env, "hevcHardwareEncodingSupported",
                &MediaCodecInfoUtils::hevcHardwareEncodingSupported);
    }
};

/// `android.os.Build$VERSION`
///
/// The engine version-gates on `SDK_INT`; unanswered it reads zero and every
/// `if (SDK_INT >= X)` takes the legacy branch. 33 (Android 13) is what
/// `docs/traces/` shows the real client running; raise it only on that evidence.
class BuildVersion : public jnivm::Object {
public:
    static jint SDK_INT;

    static void Register(ENV* env) {
        env->GetClass<BuildVersion>("android/os/Build$VERSION");
        auto c = env->GetClass("android/os/Build$VERSION");
        c->Hook(env, "SDK_INT", &BuildVersion::SDK_INT);
    }
};

jint BuildVersion::SDK_INT = 33;

} // namespace cordial

// Defined in accessibility.cpp.
namespace cordial {
void register_accessibility_classes(jnivm::ENV* env);
}

// Defined in cookies.cpp.
namespace cordial {
void register_cookie_classes(jnivm::ENV* env);
}

// Defined in audio_classes.cpp.
namespace cordial {
void register_audio_classes(jnivm::ENV* env);
}

// Defined in clipboard.cpp.
namespace cordial {
void register_clipboard_classes(jnivm::ENV* env);
}

// Defined in local_storage.cpp.
namespace cordial {
void register_local_storage_classes(jnivm::ENV* env);
}

// Defined in platform_classes.cpp.
namespace cordial {
void register_platform_classes(jnivm::ENV* env);
}

// Defined in battery.cpp.
namespace cordial {
void register_battery_classes(jnivm::ENV* env);
}

// -------------------------------------------------------- the identity, in and out
//
// Cordial's own boundary, not Roblox's: `crates/cordial-runtime/src/identity.rs`
// owns the parse and the file, where the tests and the non-printing `Debug` are,
// and this side owns the mirrors the engine reads.

/// Hand the mirrors an identity. Called on a restore before anything starts,
/// and again on every `DID_LOG_IN`.
///
/// Copies out of both pointers before returning, so the caller may free them.
extern "C" void cordial_identity_publish(long long user_id, const char* username,
                                         const char* display_name, long long membership_type,
                                         int is_under13, int has_subscription) {
    std::lock_guard<std::mutex> lock(cordial::g_identity_mutex);
    cordial::g_identity_user_id = static_cast<jlong>(user_id);
    cordial::g_identity_username = username ? username : "";
    cordial::g_identity_display_name = display_name ? display_name : "";
    cordial::g_identity_membership = static_cast<jint>(membership_type);
    cordial::g_identity_under13 = is_under13 != 0;
    cordial::g_identity_subscription = has_subscription != 0;
    cordial::g_identity_known = true;
}

/// Put the mirrors back to reporting nobody. Everything is reset, not just the
/// id: the engine reads them at different times and would see a username with a
/// zeroed id.
extern "C" void cordial_identity_clear() {
    std::lock_guard<std::mutex> lock(cordial::g_identity_mutex);
    cordial::g_identity_user_id = 0;
    cordial::g_identity_username.clear();
    cordial::g_identity_display_name.clear();
    cordial::g_identity_membership = 0;
    cordial::g_identity_under13 = false;
    cordial::g_identity_subscription = false;
    cordial::g_identity_known = false;
}

/// Install the sinks `onDataModelNotificationCallback` reports through, or clear
/// them with null. Separate from class registration so the control run
/// (`CORDIAL_SKIP_IDENTITY=1`) differs only in whether anything listens, not in
/// whether the engine's callback resolves.
extern "C" void cordial_identity_set_sinks(void (*on_login)(const char*),
                                           void (*on_logout)()) {
    cordial::g_identity_login_sink.store(on_login, std::memory_order_release);
    cordial::g_identity_logout_sink.store(on_logout, std::memory_order_release);
}

/// Where `APP_READY` is reported, or null to stop. The hook stays registered
/// either way, as with the sinks above.
extern "C" void cordial_app_ready_set_sink(void (*on_ready)(const char*)) {
    cordial::g_app_ready_sink.store(on_ready, std::memory_order_release);
}

/// The screen the engine last reported with `APP_READY`, copied into `buf`.
///
/// Returns the full length whether or not it fit, as `snprintf` does, and 0 when
/// the engine has reported none yet. The payload is a screen name, not
/// anything about the user.
extern "C" size_t cordial_last_app_ready(char* buf, size_t n) {
    std::lock_guard<std::mutex> lock(cordial::g_app_screen_mutex);
    const std::string& screen = cordial::g_app_screen;
    if (buf && n > 0) {
        size_t copy = screen.size() < n - 1 ? screen.size() : n - 1;
        screen.copy(buf, copy);
        buf[copy] = '\0';
    }
    return screen.size();
}

/// Where `OPEN_CAPTCHA_VIEW` is delivered, or null to stop. The hook stays
/// registered either way, so "nobody listening" cannot be mistaken for an
/// engine that never asked.
extern "C" void cordial_app_bridge_set_sink(void (*on_notification)(const char*, const char*)) {
    cordial::g_app_bridge_sink.store(on_notification, std::memory_order_release);
}

/// Deliver an app-bridge notification as the engine would, for the development
/// trigger in `bin/load/`: a real security check needs an account's
/// credentials.
extern "C" void cordial_app_bridge_test_fire(const char* kind, const char* payload) {
    cordial::NativeGLJavaInterface::dispatchAppBridge(kind ? kind : "", payload ? payload : "");
}

namespace cordial {

/// `android.content.SharedPreferences` and its `Editor`.
///
/// One file per preference name under the working directory, which is per
/// profile (ADR-012). The format is Cordial's own, one type-tagged record per
/// line with the value newline-escaped:
///
/// ```text S<TAB>key<TAB>value ```
class SharedPreferences : public Object {
public:
    static std::string escape(const std::string& v) {
        std::string out;
        for (char c : v) {
            if (c == '\n') { out += "\\n"; }
            else if (c == '\\') { out += "\\\\"; }
            else { out += c; }
        }
        return out;
    }
    static std::string unescape(const std::string& v) {
        std::string out;
        for (size_t i = 0; i < v.size(); ++i) {
            if (v[i] == '\\' && i + 1 < v.size()) {
                out += (v[++i] == 'n') ? '\n' : v[i];
            } else {
                out += v[i];
            }
        }
        return out;
    }

    std::string name;
    std::map<std::string, std::string> values;
    std::mutex lock;

    /// Relative to the working directory, **not** `files_dir()`: the client runs
    /// in the profile's directory, so preferences follow the profile.
    ///
    /// The engine passes a full path: the basename keeps the file readable and a
    /// digest of the whole string stops two equal basenames colliding.
    std::string path() const {
        ::mkdir("shared_prefs", 0700);
        std::string base = name;
        auto slash = base.find_last_of('/');
        if (slash != std::string::npos) base = base.substr(slash + 1);
        std::string safe;
        for (char c : base) {
            safe += (std::isalnum(static_cast<unsigned char>(c)) || c == '.' || c == '_' || c == '-')
                        ? c : '_';
        }
        if (safe.empty()) safe = "prefs";
        // FNV-1a over the full name. Not security, just collision avoidance.
        uint64_t h = 1469598103934665603ULL;
        for (unsigned char c : name) { h ^= c; h *= 1099511628211ULL; }
        char digest[9];
        snprintf(digest, sizeof digest, "%08x", static_cast<unsigned>(h & 0xffffffffu));
        return "shared_prefs/" + safe + "-" + digest + ".prefs";
    }

    void load() {
        // `getline`, not a fixed buffer: a value is as long as the engine made
        // it, and a split line loads as a cut value.
        std::ifstream f(path());
        for (std::string s; std::getline(f, s);) {
            auto a = s.find('\t');
            if (a == std::string::npos) continue;
            auto b = s.find('\t', a + 1);
            if (b == std::string::npos) continue;
            values[s.substr(a + 1, b - a - 1)] = unescape(s.substr(b + 1));
        }
    }

    /// Written whole and renamed over the old file, since the engine reads its
    /// own state back from it. Only a temporary file written in full may replace
    /// it: unchecked, a full disk renamed an empty file over every preference.
    bool save() {
        const std::string target = path(), tmp = target + ".tmp";
        FILE* f = fopen(tmp.c_str(), "we");
        bool ok = f != nullptr;
        if (f) {
            for (auto& [k, v] : values) {
                fprintf(f, "S\t%s\t%s\n", k.c_str(), escape(v).c_str());
            }
            // What is still buffered fails only at `fclose`, what was already
            // flushed only in `ferror`.
            ok = !ferror(f);
            ok = fclose(f) == 0 && ok;
            ok = ok && rename(tmp.c_str(), target.c_str()) == 0;
        }
        if (!ok) {
            cordial_logf(CORDIAL_LOG_WARN, "prefs", "could not save %s: %s", target.c_str(),
                         strerror(errno));
            unlink(tmp.c_str());
        }
        return ok;
    }
};

/// Returned by `SharedPreferences.edit()`. Android's editor stages changes and
/// applies them on `apply`/`commit`; this does the same rather than writing
/// through, because the engine batches and a write-through would fsync per key.
class SharedPreferencesEditor : public Object {
public:
    std::shared_ptr<SharedPreferences> owner;
    std::map<std::string, std::string> staged;
    std::vector<std::string> removed;
    bool clear_all = false;

    // Returned by every put/remove/clear so the engine can chain them, exactly
    // as Android's Editor does. libjnivm converts a `shared_ptr` return value
    // itself, so there is no `to_jni` here and must not be.
    std::shared_ptr<SharedPreferencesEditor> self(ENV*) {
        return std::static_pointer_cast<SharedPreferencesEditor>(shared_from_this());
    }
    std::shared_ptr<SharedPreferencesEditor> putString(ENV* env, std::shared_ptr<String> k,
                                                       std::shared_ptr<String> v) {
        if (k) staged[*k] = v ? std::string(*v) : std::string();
        return self(env);
    }
    std::shared_ptr<SharedPreferencesEditor> putInt(ENV* env, std::shared_ptr<String> k, jint v) {
        if (k) staged[*k] = std::to_string(v);
        return self(env);
    }
    std::shared_ptr<SharedPreferencesEditor> putLong(ENV* env, std::shared_ptr<String> k, jlong v) {
        if (k) staged[*k] = std::to_string(static_cast<long long>(v));
        return self(env);
    }
    std::shared_ptr<SharedPreferencesEditor> putFloat(ENV* env, std::shared_ptr<String> k, jfloat v) {
        if (k) staged[*k] = std::to_string(v);
        return self(env);
    }
    std::shared_ptr<SharedPreferencesEditor> putBoolean(ENV* env, std::shared_ptr<String> k,
                                                        jboolean v) {
        if (k) staged[*k] = v ? "true" : "false";
        return self(env);
    }
    std::shared_ptr<SharedPreferencesEditor> remove(ENV* env, std::shared_ptr<String> k) {
        if (k) removed.push_back(*k);
        return self(env);
    }
    std::shared_ptr<SharedPreferencesEditor> clear(ENV* env) {
        clear_all = true;
        return self(env);
    }
    /// The changes reach the in-memory store whether or not the disk takes
    /// them, as on Android, so the next save writes them again.
    bool flush() {
        if (!owner) return false;
        std::lock_guard<std::mutex> g(owner->lock);
        if (clear_all) owner->values.clear();
        for (auto& k : removed) owner->values.erase(k);
        for (auto& [k, v] : staged) owner->values[k] = v;
        staged.clear();
        removed.clear();
        clear_all = false;
        return owner->save();
    }
    /// Android's `apply` reports no failure to its caller, so there is only the
    /// log line `save` writes.
    void apply(ENV*) { flush(); }
    /// `commit` returns whether the write happened. It is written to disk
    /// synchronously here, so the answer is the write's own, and false when
    /// there is no store behind the editor at all.
    jboolean commitEditor(ENV*) { return flush() ? JNI_TRUE : JNI_FALSE; }

    static void Register(ENV* env) {
        env->GetClass<SharedPreferencesEditor>("android/content/SharedPreferences$Editor");
        auto c = env->GetClass("android/content/SharedPreferences$Editor");
        c->HookInstanceFunction(env, "putString", &SharedPreferencesEditor::putString);
        c->HookInstanceFunction(env, "putInt", &SharedPreferencesEditor::putInt);
        c->HookInstanceFunction(env, "putLong", &SharedPreferencesEditor::putLong);
        c->HookInstanceFunction(env, "putFloat", &SharedPreferencesEditor::putFloat);
        c->HookInstanceFunction(env, "putBoolean", &SharedPreferencesEditor::putBoolean);
        c->HookInstanceFunction(env, "remove", &SharedPreferencesEditor::remove);
        c->HookInstanceFunction(env, "clear", &SharedPreferencesEditor::clear);
        c->HookInstanceFunction(env, "apply", &SharedPreferencesEditor::apply);
        c->HookInstanceFunction(env, "commit", &SharedPreferencesEditor::commitEditor);
    }
};

/// The getters, and the `edit()` that hands out the editor above.
class SharedPreferencesImpl {
public:
    static std::shared_ptr<SharedPreferencesEditor> edit(ENV*, SharedPreferences* self) {
        auto e = std::make_shared<SharedPreferencesEditor>();
        e->owner = std::static_pointer_cast<SharedPreferences>(self->shared_from_this());
        return e;
    }
    static std::shared_ptr<String> getString(ENV*, SharedPreferences* self,
                                             std::shared_ptr<String> k,
                                             std::shared_ptr<String> fallback) {
        std::lock_guard<std::mutex> g(self->lock);
        auto it = k ? self->values.find(*k) : self->values.end();
        if (it == self->values.end()) return fallback;
        return std::make_shared<String>(it->second);
    }
    static jint getInt(ENV*, SharedPreferences* self, std::shared_ptr<String> k, jint fallback) {
        std::lock_guard<std::mutex> g(self->lock);
        auto it = k ? self->values.find(*k) : self->values.end();
        if (it == self->values.end()) return fallback;
        try { return std::stoi(it->second); } catch (...) { return fallback; }
    }
    static jlong getLong(ENV*, SharedPreferences* self, std::shared_ptr<String> k, jlong fallback) {
        std::lock_guard<std::mutex> g(self->lock);
        auto it = k ? self->values.find(*k) : self->values.end();
        if (it == self->values.end()) return fallback;
        try { return std::stoll(it->second); } catch (...) { return fallback; }
    }
    static jfloat getFloat(ENV*, SharedPreferences* self, std::shared_ptr<String> k,
                           jfloat fallback) {
        std::lock_guard<std::mutex> g(self->lock);
        auto it = k ? self->values.find(*k) : self->values.end();
        if (it == self->values.end()) return fallback;
        try { return std::stof(it->second); } catch (...) { return fallback; }
    }
    static jboolean getBoolean(ENV*, SharedPreferences* self, std::shared_ptr<String> k,
                               jboolean fallback) {
        std::lock_guard<std::mutex> g(self->lock);
        auto it = k ? self->values.find(*k) : self->values.end();
        if (it == self->values.end()) return fallback;
        return it->second == "true" ? JNI_TRUE : JNI_FALSE;
    }
    static jboolean contains(ENV*, SharedPreferences* self, std::shared_ptr<String> k) {
        std::lock_guard<std::mutex> g(self->lock);
        return (k && self->values.count(*k)) ? JNI_TRUE : JNI_FALSE;
    }

    static void Register(ENV* env) {
        env->GetClass<SharedPreferences>("android/content/SharedPreferences");
        auto c = env->GetClass("android/content/SharedPreferences");
        c->HookInstanceFunction(env, "edit", &SharedPreferencesImpl::edit);
        c->HookInstanceFunction(env, "getString", &SharedPreferencesImpl::getString);
        c->HookInstanceFunction(env, "getInt", &SharedPreferencesImpl::getInt);
        c->HookInstanceFunction(env, "getLong", &SharedPreferencesImpl::getLong);
        c->HookInstanceFunction(env, "getFloat", &SharedPreferencesImpl::getFloat);
        c->HookInstanceFunction(env, "getBoolean", &SharedPreferencesImpl::getBoolean);
        c->HookInstanceFunction(env, "contains", &SharedPreferencesImpl::contains);
    }
};

/// One store per name for the process's lifetime, which is what Android
/// guarantees: two `getSharedPreferences("x", …)` calls return the same
/// instance, so a write through one is visible to the other without a reload.
static std::shared_ptr<SharedPreferences> prefs_named(ENV*, const std::string& name) {
    static std::mutex reg_lock;
    static std::map<std::string, std::shared_ptr<SharedPreferences>> registry;
    std::lock_guard<std::mutex> g(reg_lock);
    auto it = registry.find(name);
    if (it != registry.end()) {
        return it->second;
    }
    auto p = std::make_shared<SharedPreferences>();
    p->name = name;
    p->load();
    registry[name] = p;
    return p;
}

/// Test hooks for cordial-linker-sys: one `commit()` through the shared store,
/// and the length a value has when a fresh process would read it off disk.
extern "C" int cordial_prefs_test_commit(const char* name, const char* key, const char* value) {
    auto e = std::make_shared<SharedPreferencesEditor>();
    e->owner = prefs_named(nullptr, name);
    e->staged[key] = value;
    return e->commitEditor(nullptr);
}
extern "C" size_t cordial_prefs_test_length_on_disk(const char* name, const char* key) {
    SharedPreferences fresh;
    fresh.name = name;
    fresh.load();
    return fresh.values[key].size();
}

/// `Context.getSharedPreferences(String, int)`.
///
/// The mode is ignored: every value describes multi-process sharing, and one
/// instance per profile holds an `flock`, so there is no second process.
static std::shared_ptr<SharedPreferences> context_get_shared_preferences(
    ENV* env, Object*, std::shared_ptr<String> name, jint) {
    return prefs_named(env, name ? std::string(*name) : std::string("default"));
}

void register_shared_preferences(ENV* env) {
    SharedPreferencesEditor::Register(env);
    SharedPreferencesImpl::Register(env);
    // Hooked on all three: the engine resolves against `android/content/Context`
    // but calls on whatever it holds, including the `Activity` or the
    // `Application` from `platform_classes.cpp`, and libjnivm does not look for
    // a hook under another class's name.
    for (const char* klass :
         {"android/content/Context", "android/app/Activity", "android/app/Application"}) {
        env->GetClass<Object>(klass);
        env->GetClass(klass)->HookInstanceFunction(env, "getSharedPreferences",
                                                   &context_get_shared_preferences);
    }
    // Put `jnivm::Object` back where `VM::VM` left it, and do not remove this.
    // libjnivm keeps ONE class per C++ type (keyed by `typeid`) and
    // `GetClass<T>(name)` overwrites it, so every later hook taking an `Object`
    // would be described with the last class above and silently never match.
    // See docs/analysis/flag-init.md §40.
    env->GetClass<Object>("java/lang/Object");
}

/// `Context.checkSelfPermission(String)`, which `WebRtcAudioRecord` calls for
/// `RECORD_AUDIO` before `startRecording` (voice chat).
///
/// It is the only shape the dex declares. `checkPermission(String,int,int)` and
/// `checkCallingOrSelfPermission(String)` are declared too and left until
/// something calls them.
///
/// **Always grants**: Cordial has no permission system to consult. What keeps
/// the microphone honest is that capture is tied to `startRecording` and
/// `stopRecording` (see `audio_classes.cpp`). `PERMISSION_GRANTED` is 0.
static jint context_check_self_permission(ENV*, Object*, std::shared_ptr<String>) {
    return 0; // PackageManager.PERMISSION_GRANTED
}

/// **`tools/hook_descriptors.py` does not check these hooks**: it only reads
/// hook calls inside a method named `Register`. Check against the dex by hand:
///
///     $ python3 tools/dex_method.py <dex-dir> checkSelfPermission
///     android/content/Context.checkSelfPermission(Ljava/lang/String;)I
void register_permission_checks(ENV* env) {
    // Same three-class loop as `register_shared_preferences`, for the same
    // reason.
    for (const char* klass :
         {"android/content/Context", "android/app/Activity", "android/app/Application"}) {
        env->GetClass<Object>(klass);
        env->GetClass(klass)->HookInstanceFunction(env, "checkSelfPermission",
                                                    &context_check_self_permission);
    }
    // Same reset as in `register_shared_preferences`, for the same reason.
    env->GetClass<Object>("java/lang/Object");
}

} // namespace cordial

extern "C" void cordial_register_android_classes(void* env_ptr) {
    auto* env = static_cast<jnivm::ENV*>(env_ptr);
    if (!env) {
        return;
    }
    cordial::StringBridge::Register(env);
    cordial::register_quote_interface(env);
    cordial::DeviceStaticParams::Register(env);
    cordial::NativeTextBoxInfo::Register(env);
    cordial::NativeGLJavaInterface::Register(env);
    cordial::NativeLocaleJavaInterface::Register(env);
    cordial::NativeUserJavaInterface::Register(env);
    cordial::SystemThemeProtocol::Register(env);
    cordial::LoggingProtocol::Register(env);
    cordial::SessionReporterJavaInterface::Register(env);
    cordial::VideoCodecCapability::Register(env);
    cordial::MediaCodecInfoUtils::Register(env);
    cordial::BuildVersion::Register(env);
    cordial::register_accessibility_classes(env);
    cordial::register_cookie_classes(env);
    cordial::register_audio_classes(env);
    cordial::register_clipboard_classes(env);
    cordial::register_shared_preferences(env);
    cordial::register_permission_checks(env);
    cordial::register_local_storage_classes(env);
    cordial::register_platform_classes(env);
    cordial::register_battery_classes(env);
    if (getenv("CORDIAL_JNI_TRACE")) {
        cordial_logf(CORDIAL_LOG_INFO, "jni", "Cordial's Java side registered");
    }
}

// ------------------------------------------------- asking the engine directly
//
// Here rather than beside `cordial_textbox_info` because it needs the full
// `cordial::NativeTextBoxInfo` defined above.

namespace cordial {
/// Defined in `game_activity.cpp`; declared rather than duplicated, so there is
/// one definition.
jnivm::ENV* process_env();
} // namespace cordial

/// `NativeGLInterface.nativeGetTextBoxInfo()`: the engine's answer to "where is
/// the focused box" now, rather than at `showKeyboard`. It is the one that
/// catches up, since a box focused before it has laid out (the search modal)
/// gets an all-zero spec at first. See `sync_text_overlay` for why
/// `showKeyboard` still comes first.
///
/// Descriptor `()Lcom/roblox/engine/jni/model/NativeTextBoxInfo;`, read with
/// `tools/dex_method.py`.
///
/// Returns 1 with `*out` filled, 0 when the engine answered null (it does for
/// the whole sign-in page), -1 on error. **A 0 is not a zeroed box:** `*out` is
/// left untouched.
extern "C" int cordial_textbox_info_now(void* fn, CordialTextBoxInfo* out,
                                        char* err, size_t err_len) {
    using Call = jobject (*)(JNIEnv*, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativeGetTextBoxInfo is not exported");
        return -1;
    }
    // **The pop has to happen on every path out, including the throwing one.**
    // This is polled ten times a second on the pump thread, so a frame leaked
    // per failure grows for as long as the box has focus. Hence a guard rather
    // than a pop before each `return`.
    struct LocalFrame {
        JNIEnv* jni;
        ~LocalFrame() {
            if (jni) jni->PopLocalFrame(nullptr);
        }
    };
    try {
        auto* jni = env->GetJNIEnv();
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        // `to_jni` parks every object it touches in the current local frame --
        // the same unbounded growth `cordial_game_activity_touch` documents.
        jni->PushLocalFrame(16);
        LocalFrame frame{jni};
        jobject r = reinterpret_cast<Call>(fn)(
            jni,
            (jobject)jnivm::JNITypes<std::shared_ptr<jnivm::Class>>::ToJNIType(env, cls));
        int rc = 0;
        if (r) {
            auto obj =
                jnivm::JNITypes<std::shared_ptr<cordial::NativeTextBoxInfo>>::JNICast(env, r);
            // `spec_known` is false for an object that never went through the
            // `<init>` hook. Reporting that as success would hand the caller a
            // default-constructed struct dressed up as geometry.
            if (obj && obj->spec_known) {
                if (out) *out = obj->spec;
                rc = 1;
            }
        }
        return rc;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}
