// `MainGameActivity.nativeAppBridgeSetInitParams`: the engine's launch state.
//
// Modern Roblox renders its own app shell, so it draws nothing until it has been
// told where the service lives, what the device is and what the viewport looks
// like. That is this object.
//
// Field names and types come from the shipping APK's dex; `InitParams`,
// `DeviceParams` and `PlatformParams` are plain field-carrying classes and
// libjnivm binds field hooks by name and descriptor.
//
// The engine never reads `PlatformParams.isKeyboardDevice` or `isMouseDevice`, so
// setting them tells it nothing about the machine (`isTouchDevice` and `dpiScale`
// are read). See docs/analysis/platform-identity.md.

#include <jnivm.h>

#include "insets.h"
#include "host_locale.h"
#include "cordial_log.h"
#include <vector>
#include <sys/statvfs.h>

#include <atomic>
#include <cctype>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <map>
#include <mutex>
#include <string>

// Defined in android_classes.cpp. Both game-loaded callbacks feed one counter
// so the join watchdog does not have to know which of them a given build calls.
extern "C" void cordial_note_game_loaded(long long place_id);
extern "C" void cordial_note_app_loaded(void);
extern "C" void cordial_note_experience_start(void);
extern "C" void cordial_note_home_ready(void);
extern "C" void cordial_note_flags_failed(void);

namespace cordial {
class Surface;

/// Convert a C++ object into a `jobject` the way libjnivm expects.
///
/// A raw `cordial::to_jni(env, p)` looks right, since libjnivm represents a `jobject` as
/// its own `Object*`, but it skips two things `ToJNIType` does: it sets
/// `obj->clazz` (without which every lookup on the object resolves against
/// `FindClass("Invalid")`), and it parks the `shared_ptr` in the local frame,
/// which keeps the object alive for the call. The failure is silent: the engine
/// reads nothing and carries on into its failure path.
template <class T>
static auto to_jni(jnivm::ENV* env, const std::shared_ptr<T>& p) {
    return jnivm::JNITypes<std::shared_ptr<T>>::ToJNIType(env, p);
}

using jnivm::Class;
using jnivm::ENV;
using jnivm::Object;
using jnivm::String;

jnivm::ENV* process_env();
std::shared_ptr<String> jstr_shared(const char* v);

/// Who is signed in — defined in `android_classes.cpp`, beside the
/// `NativeUserJavaInterface` mirror it also answers.
///
/// Declared here rather than shared through a header because the whole of the
/// framework layer's cross-file surface is declarations like these, and one
/// header for four accessors would be the only one in `native/`.
///
/// **`StartAppParams` and `NativeUserJavaInterface` have to agree.** They are
/// different calls at different times, and the engine reads both; a client that
/// starts its app shell as nobody and then answers a later query as somebody is
/// self-contradicting in a way that shows up far from here. One source, read
/// twice, is what stops that.
jlong identity_user_id();
std::string identity_username();
jint identity_membership_type();
bool identity_is_under13();
bool identity_known();

namespace {
std::shared_ptr<String> S(const char* v) {
    return std::make_shared<String>(std::string(v ? v : ""));
}
} // namespace

std::shared_ptr<String> S_pub(const char* v) { return S(v); }

/// Screen size the Activity reports. AConfiguration, PlatformParams and
/// DisplayMetrics all have to agree about this.
static int g_width = 1280;
static int g_height = 720;

/// Physical pixels per density-independent pixel, 1.0 on an ordinary desktop.
///
/// One number for `DisplayMetrics`, `Configuration` and `PlatformParams`,
/// resolved by `android::density_scale` on the Rust side. `PlatformParams` used
/// to parse `CORDIAL_DPI_SCALE` for itself, and the two parsers disagreed about
/// a value below 1 or a malformed one, so the engine was told two densities.
static float g_scale = 1.0f;

/// Tell the framework layer how big the window actually is.
///
/// `DisplayMetrics`, the User-Agent's resolution and the `AConfiguration` screen
/// size are all built from these, so the real size has to be set or they all claim
/// 1280x720. Whether the engine scales pointer deltas by any of it is
/// **INFERRED**.
void set_display_size(int width, int height) {
    g_width = width;
    g_height = height;
}

void set_display_scale(float scale) {
    if (scale > 0.0f && scale <= 8.0f) {
        g_scale = scale;
    }
}

/// The display's physical size in millimetres, or zero for "nobody knows".
///
/// Zero is a real state and not a placeholder: a compositor is entitled to
/// report no physical size for an output, and several do for virtual or
/// remote ones. `DeviceUtils::getScreenPhysicalSizeInMillimeters` returns null
/// in that case rather than a made-up number, which is the branch the engine
/// already carries a handler for.
std::atomic<int> g_width_mm{0};
std::atomic<int> g_height_mm{0};

void set_display_physical_mm(int width_mm, int height_mm) {
    g_width_mm.store(width_mm, std::memory_order_relaxed);
    g_height_mm.store(height_mm, std::memory_order_relaxed);
}

class AndroidActivity;
std::shared_ptr<Object> make_display_metrics(ENV* env);
/// Defined below with `Insets`; declared here so game_activity.cpp can
/// return one without duplicating the class.
std::shared_ptr<Insets> cordial_make_zero_insets(ENV* env);

/// Which device identity Cordial presents to the engine and to roblox.com.
///
/// `pc-windows-11` is the default. `android-tablet` is the only one that asserts a
/// mobile form factor (`InitParams.isTablet`), so it is the one for mobile-tier
/// defaults. `roblox-app` claims to be the Roblox app and no form factor at all.
/// `MetaQuest` is the Quest build behind an OpenXR session (`cordial-run
/// --guest-arm64` chooses it unless `CORDIAL_DEVICE_PROFILE` says otherwise);
/// under the PC identity a game asking `VREnabled` got false while the headset
/// rendered.
///
/// This is an identity, not a graphics-quality request: nothing has shown that
/// Roblox tiers graphics defaults off the `User-Agent`. roblox.com branches on app
/// against browser, not PC against Android, so every identity keeps the in-app web
/// view layout (docs/analysis/platform-identity.md).
///
/// The engine is Roblox's Android build whatever this says, and `osVersion` stays
/// "33" in every profile.
///
/// The accepted spellings must match `DeviceProfile::parse` in
/// `crates/cordial-runtime/src/flags.rs`, **including what an unrecognised value
/// does** (both fall back to `pc-windows-11` and say so), or the log reports one
/// identity while the engine is sent another.
enum class DeviceIdentity { RobloxApp, AndroidTablet, PcWindows11, MetaQuest };

static DeviceIdentity device_identity() {
    static const DeviceIdentity v = [] {
        const char* e = getenv("CORDIAL_DEVICE_PROFILE");
        if (!e) return DeviceIdentity::PcWindows11;
        std::string s(e);
        for (char& c : s) c = static_cast<char>(tolower(static_cast<unsigned char>(c)));
        while (!s.empty() && isspace(static_cast<unsigned char>(s.front()))) s.erase(s.begin());
        while (!s.empty() && isspace(static_cast<unsigned char>(s.back()))) s.pop_back();
        if (s.empty()) return DeviceIdentity::PcWindows11;
        if (s == "roblox-app" || s == "app" || s == "roblox") {
            return DeviceIdentity::RobloxApp;
        }
        if (s == "android-tablet" || s == "android" || s == "tablet") {
            return DeviceIdentity::AndroidTablet;
        }
        if (s == "pc" || s == "pc-windows-11" || s == "windows" || s == "windows-11") {
            return DeviceIdentity::PcWindows11;
        }
        if (s == "meta-quest" || s == "quest" || s == "metaos") {
            return DeviceIdentity::MetaQuest;
        }
        // Reported rather than guessed at, and reported here rather than only
        // in `flags.rs`: this translation unit is the one that actually
        // reaches the engine, so a value it did not understand has to be
        // visible from a run of the client alone.
        cordial_logf(CORDIAL_LOG_WARN, "cordial",
                "CORDIAL_DEVICE_PROFILE=\"%s\" is not a device profile; using "
                "pc-windows-11. Known: roblox-app, android-tablet, pc-windows-11, meta-quest",
                e);
        return DeviceIdentity::PcWindows11;
    }();
    return v;
}

static const char* device_identity_label() {
    switch (device_identity()) {
        case DeviceIdentity::AndroidTablet: return "android-tablet";
        case DeviceIdentity::PcWindows11:   return "pc-windows-11";
        case DeviceIdentity::MetaQuest:     return "meta-quest";
        case DeviceIdentity::RobloxApp:     break;
    }
    return "roblox-app";
}

/// The `getPlatformName()` answer that goes with the device identity.
///
/// Exposed for `android_classes.cpp` so the platform name cannot disagree with
/// the rest of the identity. It used to answer `"Linux"` whatever this file
/// said, so the default `pc-windows-11` profile sent a Windows 11 PC User-Agent
/// and `BuildInfo` model beside a Linux platform name -- the only one of the
/// three hosts on this machine to report Linux, while mocktail's matching
/// profile reports Windows.
const char* device_platform_name() {
    switch (device_identity()) {
        case DeviceIdentity::PcWindows11:   return "Windows";
        case DeviceIdentity::AndroidTablet: return "Android";
        // One of the engine's own platform names, and the one Roblox's Quest
        // app runs as.
        case DeviceIdentity::MetaQuest:     return "MetaOS";
        case DeviceIdentity::RobloxApp:     break;
    }
    return "Android";
}

/// Device-identity strings for surfaces that need brand, model and build fields
/// without a second `device_identity()` switch, so that `CORDIAL_DEVICE_PROFILE`
/// cannot change InitParams and the User-Agent while leaving WebRTC's `BuildInfo`
/// (`unanswered_classes.cpp`) on a stale answer.
///
/// Only what legitimately differs by profile changes: model, device and product,
/// and the Android release string. `sdk_version` stays `"33"` everywhere, because
/// `DeviceParams.osVersion` is load-bearing for Vulkan.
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

const DeviceProfile& device_profile() {
    static const DeviceProfile v = []() -> DeviceProfile {
        switch (device_identity()) {
            case DeviceIdentity::PcWindows11:
                // model matches mocktail's `class=pc model="Windows 11 PC"`
                // line; device/product keep the PC form factor distinct from
                // the tablet identity so a BuildInfo read can see the switch.
                return DeviceProfile{"Cordial", "Cordial", "Windows 11 PC",
                                     "cordial_pc", "cordial_pc", "cordial", "user",
                                     "11", "33"};
            case DeviceIdentity::AndroidTablet:
                return DeviceProfile{"Cordial", "Cordial", "Cordial", "cordial",
                                     "cordial", "cordial", "user", "13", "33"};
            case DeviceIdentity::MetaQuest:
                // Cordial's own name, not a headset model: the platform name
                // says what kind of device this is, and nothing here can say
                // which headset is on the other end of the runtime.
                return DeviceProfile{"Cordial", "Cordial", "Cordial VR", "cordial_vr",
                                     "cordial_vr", "cordial", "user", "13", "33"};
            case DeviceIdentity::RobloxApp:
                // Bare app token: no form-factor claim beyond Cordial's own
                // name, matching the User-Agent arm that drops the device block.
                return DeviceProfile{"Cordial", "Cordial", "Cordial", "cordial",
                                     "cordial", "cordial", "user", "13", "33"};
        }
        return DeviceProfile{"Cordial", "Cordial", "Cordial", "cordial", "cordial",
                             "cordial", "user", "13", "33"};
    }();
    return v;
}

/// The base URL `InitParams` hands the engine. A constant of its own so the
/// value can be read back out (`cordial_base_url`) and pinned by a test against
/// the capture, rather than by a grep of this file.
static constexpr const char kBaseUrl[] = "https://www.roblox.com/";

/// The `User-Agent` the engine puts on every HTTP request it makes.
///
/// It has the shape of the real client's (see
/// `docs/traces/waydroid-roblox-startup.log.gz`) with Cordial's own honest values:
/// installed memory, window size, density, API level and engine version. The
/// device name stays `Cordial`; matching the format is not claiming to be hardware
/// we are not. **INFERRED** that any of this matters to the server.
///
/// [`device_identity`] chooses the shape:
///
/// - `AndroidTablet`: the trace's shape.
/// - `PcWindows11`: swaps `Android`/`Tablet` for `Windows`/`Desktop` (they would contradict `isTablet`), drops the API-level slot and names `Cordial` instead of `GooglePlayStore`. Nobody has captured the real Windows client, so no NT version or build number is invented. roblox.com reads it as `data-app-type="uwp"`.
/// - `RobloxApp`: only the trailing `RobloxApp/<v>(GlobalDist; ...)` token, with no device block. `InitParams` already carries those facts on a route the engine reads.
static std::string build_user_agent() {
    long ram_mb = 0;
    if (FILE* f = fopen("/proc/meminfo", "re")) {
        char line[256];
        while (fgets(line, sizeof line, f)) {
            long kb = 0;
            if (sscanf(line, "MemTotal: %ld kB", &kb) == 1) {
                ram_mb = kb / 1024;
                break;
            }
        }
        fclose(f);
    }

    // The engine build is four parts (2.730.0.790); the app version the real
    // client puts in its User-Agent is three (2.732.1043 for engine
    // 2.732.0.1043), dropping the third. Derived rather than hardcoded, so it
    // cannot go stale across an APK update the way `nativeSetRobloxVersion`'s
    // literal silently did.
    std::string app = "0.0.0";
    if (const char* v = getenv("CORDIAL_ENGINE_VERSION")) {
        std::string ver(v);
        std::vector<std::string> parts;
        size_t start = 0;
        for (size_t i = 0; i <= ver.size(); ++i) {
            if (i == ver.size() || ver[i] == '.') {
                parts.push_back(ver.substr(start, i - start));
                start = i + 1;
            }
        }
        if (parts.size() == 4) {
            app = parts[0] + "." + parts[1] + "." + parts[3];
        }
    }

    char buf[512];
    switch (device_identity()) {
        case DeviceIdentity::PcWindows11:
            snprintf(buf, sizeof buf,
                     "Mozilla/5.0 (%ldMB; %dx%d; 160x160; %dx%d; Cordial) "
                     "AppleWebKit/537.36 (KHTML, like Gecko)  ROBLOX Windows App %s Desktop "
                     "Hybrid()  Cordial RobloxApp/%s (GlobalDist; Cordial)",
                     ram_mb, g_width, g_height, g_width, g_height, app.c_str(), app.c_str());
            break;
        case DeviceIdentity::AndroidTablet:
            snprintf(buf, sizeof buf,
                     "Mozilla/5.0 (%ldMB; %dx%d; 160x160; %dx%d; Cordial; 33) "
                     "AppleWebKit/537.36 (KHTML, like Gecko)  ROBLOX Android App %s Tablet "
                     "Hybrid()  GooglePlayStore RobloxApp/%s (GlobalDist; GooglePlayStore)",
                     ram_mb, g_width, g_height, g_width, g_height, app.c_str(), app.c_str());
            break;
        // The Quest identity sends the bare app token too. What the real
        // Quest app puts in its User-Agent has not been captured here, and a
        // guessed device clause would be a claim nothing supports.
        case DeviceIdentity::MetaQuest:
        case DeviceIdentity::RobloxApp:
            // No space before the parenthesis, matching the clause Sober's
            // own `WebViewUserAgent` carries verbatim. The real Android
            // client's capture in `docs/traces/` has a space there and the
            // other two arms above keep it; this arm copies the shape that
            // was read off a working client on this machine rather than
            // normalising it to the other one, because which of the two
            // roblox.com's parser prefers is not something anybody here has
            // established, and the one with a live client behind it is the
            // safer copy.
            //
            // `ram_mb`, `g_width` and `g_height` are deliberately unused
            // here; see the doc above on why the device block is the part
            // worth dropping.
            (void)ram_mb;
            snprintf(buf, sizeof buf, "RobloxApp/%s(GlobalDist; Cordial)", app.c_str());
            break;
    }
    return std::string(buf);
}

} // namespace cordial

/// Hands `build_user_agent`'s exact answer to the Rust side.
///
/// The web view and `NativeGLInterface.setWebviewUserAgent` must present the
/// identical string `InitParams.userAgent` was built with. A second copy of the
/// function in Rust would drift, so this is a getter over the same one.
///
/// Fills a caller-owned buffer and returns the full length whether or not it fit,
/// as `snprintf` does, so truncation can be told from success.
extern "C" size_t cordial_build_user_agent(char* buf, size_t n) {
    std::string ua = cordial::build_user_agent();
    if (buf && n > 0) {
        size_t copy = ua.size() < n - 1 ? ua.size() : n - 1;
        ua.copy(buf, copy);
        buf[copy] = '\0';
    }
    return ua.size();
}

/// The base URL `InitParams.baseURL` is built with, for the test that holds it
/// to the real client's. Same `snprintf`-style contract as
/// `cordial_build_user_agent`: the full length is returned whether or not it fit.
extern "C" size_t cordial_base_url(char* buf, size_t n) {
    size_t len = std::strlen(cordial::kBaseUrl);
    if (buf && n > 0) {
        size_t copy = len < n - 1 ? len : n - 1;
        std::memcpy(buf, cordial::kBaseUrl, copy);
        buf[copy] = '\0';
    }
    return len;
}

namespace cordial {

/// `android.util.DisplayMetrics`
///
/// The engine asks the Activity for these and reads `density` off the result.
/// Android's density is the scale factor against 160 dpi — a desktop display at
/// roughly 96 dpi is therefore *below* 1.0, not above it, and reporting a
/// phone's 2.5-3.0 here would make the client lay itself out for a screen held
/// at arm's length.
class DisplayMetrics : public Object {
public:
    jfloat density = 1.0f;
    jfloat scaledDensity = 1.0f;
    jfloat xdpi = 96.0f;
    jfloat ydpi = 96.0f;
    jint densityDpi = 160;
    jint widthPixels = 1280;
    jint heightPixels = 720;

    static std::shared_ptr<DisplayMetrics> Create(ENV* env, int width, int height) {
        auto p = std::make_shared<DisplayMetrics>();
        p->widthPixels = width;
        p->heightPixels = height;
        // Android's density is the number of physical pixels per
        // density-independent pixel. On a HiDPI output the surface is already
        // twice as many pixels wide, so density 2 makes the engine lay the
        // same 1920 dp interface over 3840 pixels instead of laying out 3840
        // dp of interface at one pixel each. The two have to move together:
        // raising density without also raising `g_width` is what made the
        // earlier density experiment wreck the layout.
        p->density = g_scale;
        p->scaledDensity = g_scale;
        p->densityDpi = static_cast<jint>(160.0f * g_scale + 0.5f);
        p->xdpi = p->ydpi = 96.0f * g_scale;
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<DisplayMetrics>("android/util/DisplayMetrics");
        auto c = env->GetClass("android/util/DisplayMetrics");
#define F(name) c->HookInstance(env, #name, &DisplayMetrics::name)
        F(density); F(scaledDensity); F(xdpi); F(ydpi); F(densityDpi);
        F(widthPixels); F(heightPixels);
#undef F
    }
};


/// `android.content.res.Configuration`
///
/// Eighteen fields, all read by the engine, and an unanswered one is zero, which
/// is a specific wrong answer: `densityDpi` 0 is a screen with no pixels and
/// `fontScale` 0.0 scales every glyph to nothing.
///
/// The numeric fields come from the same `g_width`/`g_height` and 160 dpi as
/// `DisplayMetrics`, because AConfiguration, PlatformParams and DisplayMetrics
/// have to agree. The categorical ones describe this machine (hardware keyboard,
/// no D-pad), with Android's own constants named below.
// Both defined at the bottom of this file, beside their setters, and declared
// here because the fields that use them are built above that point.
//
// **Do not wrap these in another `namespace cordial {}`.** This is already inside
// one, so that declares `cordial::cordial::...`, which nothing defines, and
// `--gc-sections` can hide the link error until a caller is live.

/// The desktop's dark/light preference as `Configuration.uiMode` night bits.
jint ui_mode_night_bits();
/// Whether the display backend found a touchscreen on the seat, resolved
/// against `CORDIAL_INPUT_TOUCH` before it gets here.
bool host_has_touchscreen();

class Configuration : public Object {
public:
    // Android constants, spelled out so a reader does not have to trust a bare
    // integer. These are platform API values, not anything read out of Roblox.
    static constexpr jint kOrientationPortrait  = 1;
    static constexpr jint kOrientationLandscape = 2;
    static constexpr jint kTouchscreenNoTouch   = 1;
    static constexpr jint kTouchscreenFinger    = 3;
    static constexpr jint kKeyboardQwerty       = 2;
    static constexpr jint kKeyboardHiddenNo     = 1;
    static constexpr jint kHardKeyboardHiddenNo = 1;
    static constexpr jint kNavigationNoNav      = 1;
    static constexpr jint kNavigationHiddenNo   = 1;
    static constexpr jint kUiModeTypeNormal     = 1;
    static constexpr jint kUiModeNightNo        = 0x10;
    static constexpr jint kScreenlayoutSizeLarge = 0x03;
    static constexpr jint kScreenlayoutLongNo    = 0x10;
    static constexpr jint kColorModeWideCgNo     = 0x01;

    jfloat fontScale = 1.0f;
    jint densityDpi = 160;
    jint screenWidthDp = 1280;
    jint screenHeightDp = 720;
    jint smallestScreenWidthDp = 720;
    jint orientation = kOrientationLandscape;
    /// A desktop window is not a phone screen and not a watch. Large rather
    /// than XLarge because the window is resizable and usually well under a
    /// tablet's dimensions.
    jint screenLayout = kScreenlayoutSizeLarge | kScreenlayoutLongNo;
    /// The desktop's preference, from `cordial_set_ui_mode_night`: the engine
    /// believes whatever is here, and a fixed "not night" leaves it light under a
    /// dark desktop.
    jint uiMode = kUiModeTypeNormal | cordial::ui_mode_night_bits();
    jint colorMode = kColorModeWideCgNo;
    /// `TOUCHSCREEN_FINGER` when the host has a touchscreen, `NOTOUCH` when it
    /// does not. This and `PlatformParams.isTouchDevice` describe the same fact
    /// and must agree.
    ///
    /// The engine reads this once, inside `initializeNativeCode`. Whether the seat
    /// has reported its touchscreen by then is untested; `isTouchDevice` is the
    /// field measured to matter.
    jint touchscreen = kTouchscreenNoTouch;
    jint keyboard = kKeyboardQwerty;
    jint keyboardHidden = kKeyboardHiddenNo;
    jint hardKeyboardHidden = kHardKeyboardHiddenNo;
    jint navigation = kNavigationNoNav;
    jint navigationHidden = kNavigationHiddenNo;
    /// No SIM. 0 is `MCC_UNDEFINED`/`MNC_UNDEFINED` and is the honest answer
    /// for a desktop, not a placeholder — this is the one pair where zero is
    /// what Android itself would report.
    jint mcc = 0;
    jint mnc = 0;
    /// Android 14 and up; 0 means "no adjustment", which is correct here.
    jint fontWeightAdjustment = 0;

    static std::shared_ptr<Configuration> Create(ENV* env, int width, int height) {
        auto p = std::make_shared<Configuration>();
        p->touchscreen =
            cordial::host_has_touchscreen() ? kTouchscreenFinger : kTouchscreenNoTouch;
        // density is `g_scale` at 160 dpi, so dp and px differ by exactly that
        // factor. The engine is given pixels everywhere else, so divide here
        // rather than pretending a 4K surface is a 4K-wide phone.
        p->screenWidthDp = static_cast<jint>(width / g_scale);
        p->screenHeightDp = static_cast<jint>(height / g_scale);
        p->smallestScreenWidthDp =
            static_cast<jint>((width < height ? width : height) / g_scale);
        p->densityDpi = static_cast<jint>(160.0f * g_scale + 0.5f);
        p->orientation = width >= height ? kOrientationLandscape : kOrientationPortrait;
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<Configuration>("android/content/res/Configuration");
        auto c = env->GetClass("android/content/res/Configuration");
#define F(name) c->HookInstance(env, #name, &Configuration::name)
        F(fontScale); F(densityDpi); F(screenWidthDp); F(screenHeightDp);
        F(smallestScreenWidthDp); F(orientation); F(screenLayout); F(uiMode);
        F(colorMode); F(touchscreen); F(keyboard); F(keyboardHidden);
        F(hardKeyboardHidden); F(navigation); F(navigationHidden);
        F(mcc); F(mnc); F(fontWeightAdjustment);
#undef F
    }
};

/// `android.graphics.Point`
///
/// Two int fields. The engine reads them by field id after a `FindClass`, so
/// both have to be hooked -- an unresolved field is not a field that reads
/// zero, and `getViewportDisplaySize` has a distinct log line for failing to
/// get them.
class Point : public Object {
public:
    jint x = 0;
    jint y = 0;

    static std::shared_ptr<Point> Create(ENV* env, jint x, jint y) {
        auto p = std::make_shared<Point>();
        p->x = x;
        p->y = y;
        jnivm::JNITypes<std::shared_ptr<Point>>::ToJNIType(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<Point>("android/graphics/Point");
        auto c = env->GetClass("android/graphics/Point");
        c->HookInstance(env, "x", &Point::x);
        c->HookInstance(env, "y", &Point::y);
    }
};

/// `com.roblox.platform.util.DeviceUtils`
///
/// The dex of 2.749.0.1427 declares the getter static, taking a `Context`, and
/// the engine calls it three times per start. The hook here used to take no
/// argument, so it never matched and the engine logged `Call to
/// getScreenPhysicalSizeInMillimeters returned null` whatever the size was
/// (issue #279).
///
/// **Null when the size is unknown, never a guess.** The engine has a handler
/// for that. A compositor that reports no physical size for an output, common
/// for virtual and remote ones, gets the null, and so does X11.
class DeviceUtils : public Object {
public:
    static std::shared_ptr<Point> getScreenPhysicalSizeInMillimeters(ENV* env, Class*,
                                                                     std::shared_ptr<Object>) {
        const int w = g_width_mm.load(std::memory_order_relaxed);
        const int h = g_height_mm.load(std::memory_order_relaxed);
        if (w <= 0 || h <= 0) {
            return nullptr;
        }
        return Point::Create(env, w, h);
    }

    static void Register(ENV* env) {
        env->GetClass<DeviceUtils>("com/roblox/platform/util/DeviceUtils");
        auto c = env->GetClass("com/roblox/platform/util/DeviceUtils");
        // libjnivm derives the descriptor from the C++ signature, so `Object`
        // is named `Context` while this is hooked and put back after, as
        // `register_shared_preferences` does. A `Context` class of our own
        // would bind, then throw on the activity the engine actually passes.
        env->GetClass<Object>("android/content/Context");
        c->Hook(env, "getScreenPhysicalSizeInMillimeters",
                &DeviceUtils::getScreenPhysicalSizeInMillimeters);
        env->GetClass<Object>("java/lang/Object");
    }
};

std::shared_ptr<Insets> cordial_make_zero_insets(ENV* env) { return Insets::Create(env); }

/// `androidx.core.view.WindowInsetsCompat$Type`
///
/// Nine static methods returning the bitmask AndroidX uses to name each inset
/// family. The engine calls them to build a mask it then passes to
/// `GameActivity.getWindowInsets(int)`.
///
/// **The exact bit values do not need to match AndroidX's**, and pretending
/// otherwise would be the guess. What has to hold is that they are distinct
/// and stable within one process, because the only consumer of the mask is
/// Cordial's own `getWindowInsets`, which answers zero insets for every family.
/// Distinct powers of two satisfy that. If a future change makes Cordial return
/// real insets per family, these become load-bearing and should be taken from
/// the capture rather than from here.
class WindowInsetsCompatType : public Object {
public:
    static jint statusBars(ENV*, Class*)              { return 1 << 0; }
    static jint navigationBars(ENV*, Class*)          { return 1 << 1; }
    static jint captionBar(ENV*, Class*)              { return 1 << 2; }
    static jint ime(ENV*, Class*)                     { return 1 << 3; }
    static jint systemGestures(ENV*, Class*)          { return 1 << 4; }
    static jint mandatorySystemGestures(ENV*, Class*) { return 1 << 5; }
    static jint tappableElement(ENV*, Class*)         { return 1 << 6; }
    static jint displayCutout(ENV*, Class*)           { return 1 << 7; }
    static jint systemBars(ENV*, Class*)              { return (1 << 0) | (1 << 1) | (1 << 2); }

    static void Register(ENV* env) {
        env->GetClass<WindowInsetsCompatType>("androidx/core/view/WindowInsetsCompat$Type");
        auto c = env->GetClass("androidx/core/view/WindowInsetsCompat$Type");
#define M(name) c->Hook(env, #name, &WindowInsetsCompatType::name)
        M(statusBars); M(navigationBars); M(captionBar); M(ime);
        M(systemGestures); M(mandatorySystemGestures); M(tappableElement);
        M(displayCutout); M(systemBars);
#undef M
    }
};

/// `android.view.Surface`
///
/// Typed rather than a bare Object because StartAppParams.surface is declared
/// `Landroid/view/Surface;` and libjnivm matches accessors on the descriptor it
/// derives from the C++ return type.
class AppSurface : public Object {
public:
    static std::shared_ptr<AppSurface> Create(ENV* env) {
        auto p = std::make_shared<AppSurface>();
        to_jni(env, p);
        return p;
    }
    static void Register(ENV* env) {
        env->GetClass<AppSurface>("android/view/Surface");
    }
};

/// `java.util.Map`, enough of it for the flag result's cache.
class JavaMap : public Object {
public:
    std::map<std::string, jboolean> entries;

    jint size(ENV*) { return static_cast<jint>(entries.size()); }
    jboolean isEmpty(ENV*) { return entries.empty(); }

    static std::shared_ptr<JavaMap> Create(ENV* env) {
        auto p = std::make_shared<JavaMap>();
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<JavaMap>("java/util/Map");
        auto c = env->GetClass("java/util/Map");
        c->HookInstanceFunction(env, "size", &JavaMap::size);
        c->HookInstanceFunction(env, "isEmpty", &JavaMap::isEmpty);
    }
};

/// `java.util.ArrayList`, enough of it to hand the engine an (empty) `List`.
///
/// It exists for `nativePostClientSettingsLoadedInitialization3(List)`, the
/// finishing step of the client-settings handshake, which needs a real object.
///
/// The list is Android's `getHistoricalProcessExitReasons()` (the dex's generic
/// signature says `List<ApplicationExitInfoCpp>`), so empty is the correct value:
/// no prior abnormal exit. Inventing entries would report crashes that did not
/// happen. See docs/analysis/flag-init.md.
class JavaList : public Object {
public:
    jint size(ENV*) { return 0; }
    jboolean isEmpty(ENV*) { return true; }
    std::shared_ptr<Object> get(ENV*, jint) { return nullptr; }

    static std::shared_ptr<JavaList> ctor(ENV* env, Class*) {
        auto p = std::make_shared<JavaList>();
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<JavaList>("java/util/ArrayList");
        auto c = env->GetClass("java/util/ArrayList");
        c->Hook(env, "<init>", &JavaList::ctor);
        c->HookInstanceFunction(env, "size", &JavaList::size);
        c->HookInstanceFunction(env, "isEmpty", &JavaList::isEmpty);
        c->HookInstanceFunction(env, "get", &JavaList::get);

        // And again on the interface, because that is the name the engine looks the methods up
        // under. libjnivm resolves against the exact class it is given and does not walk up to
        // an interface as ART does, so registering on `ArrayList` alone leaves
        // `java/util/List` `size` and `get` as stubs. Keep both.
        env->GetClass<JavaList>("java/util/List");
        auto i = env->GetClass("java/util/List");
        i->HookInstanceFunction(env, "size", &JavaList::size);
        i->HookInstanceFunction(env, "isEmpty", &JavaList::isEmpty);
        i->HookInstanceFunction(env, "get", &JavaList::get);
    }
};

/// `java.util.Locale`
///
/// Reached as `configuration.getLocales().get(0)`. The engine reads all four
/// components; script and variant are legitimately empty for a POSIX locale.
class JavaLocale : public Object {
public:
    std::shared_ptr<String> getLanguage(ENV*) { return S(host_locale().language.c_str()); }
    std::shared_ptr<String> getCountry(ENV*) { return S(host_locale().country.c_str()); }
    std::shared_ptr<String> getScript(ENV*) { return S(""); }
    std::shared_ptr<String> getVariant(ENV*) { return S(""); }
    std::shared_ptr<String> toString(ENV*) { return S(host_locale().tag().c_str()); }

    static std::shared_ptr<JavaLocale> Create(ENV* env) {
        auto p = std::make_shared<JavaLocale>();
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<JavaLocale>("java/util/Locale");
        auto c = env->GetClass("java/util/Locale");
        c->HookInstanceFunction(env, "getLanguage", &JavaLocale::getLanguage);
        c->HookInstanceFunction(env, "getCountry", &JavaLocale::getCountry);
        c->HookInstanceFunction(env, "getScript", &JavaLocale::getScript);
        c->HookInstanceFunction(env, "getVariant", &JavaLocale::getVariant);
        c->HookInstanceFunction(env, "toString", &JavaLocale::toString);
    }
};

/// `android.os.LocaleList`
///
/// `Configuration.getLocales()` returns one and the engine immediately asks it
/// for `size()`. A null there is not survivable.
class LocaleList : public Object {
public:
    jint size(ENV*) { return 1; }
    jboolean isEmpty(ENV*) { return false; }
    std::shared_ptr<JavaLocale> get(ENV* env, jint) { return JavaLocale::Create(env); }

    static std::shared_ptr<LocaleList> Create(ENV* env) {
        auto p = std::make_shared<LocaleList>();
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<LocaleList>("android/os/LocaleList");
        auto c = env->GetClass("android/os/LocaleList");
        c->HookInstanceFunction(env, "size", &LocaleList::size);
        c->HookInstanceFunction(env, "isEmpty", &LocaleList::isEmpty);
        c->HookInstanceFunction(env, "get", &LocaleList::get);
    }
};

static std::shared_ptr<LocaleList> configuration_get_locales(ENV* env, Object*) {
    return LocaleList::Create(env);
}

/// `com.roblox.client.flags.NativeFlagsInitResult`
///
/// `nativeInitializeNativeFlags` returns one of these, which the engine builds
/// itself over JNI (`new NativeFlagsInitResult(id)`, then `addBoolean` per flag).
/// Without it every flag load fails.
///
/// **`<init>` must be a static hook.** libjnivm rewrites every *instance* lookup
/// of `<init>` into a *static* one returning the class
/// (`jnivm/internal/method.cpp`), so an instance-hooked constructor is never
/// found. Register it with `Class::Hook` as a static `(ENV*, Class*, jint)`
/// factory. See docs/analysis/flag-init.md.
class NativeFlagsInitResult : public Object {
public:
    jint providerId = 0;
    std::shared_ptr<JavaMap> cached;

    std::shared_ptr<JavaMap>& map(ENV* env) {
        if (!cached) {
            cached = JavaMap::Create(env);
        }
        return cached;
    }

    static std::shared_ptr<NativeFlagsInitResult> ctor(ENV* env, Class*, jint id) {
        auto p = std::make_shared<NativeFlagsInitResult>();
        p->providerId = id;
        p->map(env);
        to_jni(env, p);
        return p;
    }
    void addBoolean(ENV* env, std::shared_ptr<String> name, jboolean value, jboolean) {
        if (name) {
            map(env)->entries[*name] = value;
        }
    }
    jint getNativeFlagProviderId(ENV*) { return providerId; }
    std::shared_ptr<JavaMap> getBooleanCachedMap(ENV* env) { return map(env); }
    jboolean resolveFlagValue(ENV* env, std::shared_ptr<String> name) {
        if (!name) {
            return false;
        }
        auto& m = map(env)->entries;
        auto it = m.find(*name);
        return it != m.end() ? it->second : false;
    }

    static void Register(ENV* env) {
        env->GetClass<NativeFlagsInitResult>("com/roblox/client/flags/NativeFlagsInitResult");
        auto c = env->GetClass("com/roblox/client/flags/NativeFlagsInitResult");
        c->Hook(env, "<init>", &NativeFlagsInitResult::ctor);
        c->HookInstanceFunction(env, "addBoolean", &NativeFlagsInitResult::addBoolean);
        // The other three the dex declares. They were written and then not
        // registered, so the class answered `<init>` and `addBoolean` and handed
        // back an unresolved stub for every question about what it had stored --
        // including `resolveFlagValue`, which is the engine asking for a flag it
        // just cached and getting whatever a stub returns instead of the value.
        //
        //     com/roblox/client/flags/NativeFlagsInitResult getNativeFlagProviderId ()I
        //     com/roblox/client/flags/NativeFlagsInitResult getBooleanCachedMap    ()Ljava/util/Map;
        //     com/roblox/client/flags/NativeFlagsInitResult resolveFlagValue       (Ljava/lang/String;)Z
        //
        // An implemented method that is never registered is the same silent
        // failure as a mismatched descriptor and does not show up in a grep for
        // the method name, which is why this survived a hook audit that was
        // looking for exactly this.
        c->HookInstanceFunction(env, "getNativeFlagProviderId",
                                &NativeFlagsInitResult::getNativeFlagProviderId);
        c->HookInstanceFunction(env, "getBooleanCachedMap",
                                &NativeFlagsInitResult::getBooleanCachedMap);
        c->HookInstanceFunction(env, "resolveFlagValue",
                                &NativeFlagsInitResult::resolveFlagValue);
        c->HookInstanceFunction(env, "getNativeFlagProviderId",
                                &NativeFlagsInitResult::getNativeFlagProviderId);
        c->HookInstanceFunction(env, "getBooleanCachedMap",
                                &NativeFlagsInitResult::getBooleanCachedMap);
        c->HookInstanceFunction(env, "resolveFlagValue",
                                &NativeFlagsInitResult::resolveFlagValue);
    }
};

/// `org.json.JSONObject`
///
/// Just enough of it for `ClientLocalFlags.getAll()` to return something real
/// instead of the unresolved-symbol default (null), which is not safe to hand
/// back to engine code that might call methods on it.
class JSONObject : public Object {
public:
    std::shared_ptr<JavaMap> cached;
    std::shared_ptr<JavaMap>& map(ENV* env) {
        if (!cached) {
            cached = JavaMap::Create(env);
        }
        return cached;
    }

    static std::shared_ptr<JSONObject> ctor(ENV* env, Class*) {
        auto p = std::make_shared<JSONObject>();
        p->map(env);
        to_jni(env, p);
        return p;
    }
    jint length(ENV* env) { return static_cast<jint>(map(env)->entries.size()); }

    static void Register(ENV* env) {
        env->GetClass<JSONObject>("org/json/JSONObject");
        auto c = env->GetClass("org/json/JSONObject");
        c->Hook(env, "<init>", &JSONObject::ctor);
        c->HookInstanceFunction(env, "length", &JSONObject::length);
    }
};

/// `com.roblox.engine.jni.model.ClientLocalFlags`
///
/// What `NativeGLInterface.readLocalFlags()` returns: the engine builds it with
/// `new ClientLocalFlags()`, then repeated `add(name, value)`. `<init>` uses the
/// same static-factory idiom as `NativeFlagsInitResult` above, for the same
/// libjnivm reason.
class ClientLocalFlags : public Object {
public:
    std::map<std::string, std::string> entries;

    static std::shared_ptr<ClientLocalFlags> ctor(ENV* env, Class*) {
        auto p = std::make_shared<ClientLocalFlags>();
        to_jni(env, p);
        return p;
    }
    void add(ENV*, std::shared_ptr<String> name, std::shared_ptr<String> value) {
        if (name) {
            entries[*name] = value ? *value : std::string();
        }
    }
    jboolean isEmpty(ENV*) { return entries.empty(); }
    jint size(ENV*) { return static_cast<jint>(entries.size()); }
    std::shared_ptr<JSONObject> getAll(ENV* env) {
        auto p = std::make_shared<JSONObject>();
        auto& m = p->map(env)->entries;
        for (auto& kv : entries) {
            // JavaMap's cache stores jboolean; ClientLocalFlags' values are
            // strings, so only presence/absence survives this bridge. Nothing
            // downstream in this build reads getAll()'s contents (see the
            // bridge function below), so this exists to make the call safe,
            // not to carry real values through it.
            m[kv.first] = true;
        }
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<ClientLocalFlags>("com/roblox/engine/jni/model/ClientLocalFlags");
        auto c = env->GetClass("com/roblox/engine/jni/model/ClientLocalFlags");
        c->Hook(env, "<init>", &ClientLocalFlags::ctor);
        c->HookInstanceFunction(env, "add", &ClientLocalFlags::add);
        c->HookInstanceFunction(env, "isEmpty", &ClientLocalFlags::isEmpty);
        c->HookInstanceFunction(env, "size", &ClientLocalFlags::size);
        c->HookInstanceFunction(env, "getAll", &ClientLocalFlags::getAll);
    }
};

/// `com.roblox.client.startup.NativeHelper`: the engine's status channel back into
/// the app.
///
/// `onFlagsFailed` fires on every launch and **does not mean the flags failed to
/// load**. It does not gate rendering or the content store, and what it tests is
/// unknown. See docs/analysis/flag-init.md and render-gate.md.
///
/// On some machines the state it reports leads to a crash on first launch (`Can't
/// initialize the TaskScheduler before flags have been loaded`, GitHub #21): a
/// race between the engine's "Main" thread and Cordial's app bridge start calls.
/// Why some hosts lose the race is **INFERRED** (flag-init.md §50 and §51).
class NativeHelper : public Object {
public:
    static void onFlagsFailed(ENV*, Object*) {
        cordial_note_flags_failed();
        cordial_logf(CORDIAL_LOG_INFO, "roblox",
            "flags: engine reported onFlagsFailed (the flag data did "
            "load, and this blocks neither startup nor the content store — "
            "what the verdict actually tests is still unknown; see "
            "docs/analysis/flag-init.md)");
    }
    /// The buffer is the flag cache the engine hands back for the app to keep.
    /// On Android that is where `flag_cache.dat` comes from — Sober's log writes
    /// it a second after this fires, 362 KB compressed.
    ///
    /// The parameter type is the whole point of this declaration. libjnivm
    /// derives the hook's descriptor from these C++ types, and the engine looks
    /// the method up as `(Ljava/nio/ByteBuffer;)V`. This took
    /// `std::shared_ptr<Object>` until now, which derives `(Ljava/lang/Object;)V`
    /// — so the hook registered, the symbol resolved, and it could never once be
    /// called. `tools/hook_descriptors.py` is what found it, and this was one of
    /// only two such hooks left in the tree.
    static void onFlagsLoaded(ENV*, Object*, std::shared_ptr<jnivm::ByteBuffer> buf) {
        cordial_logf(CORDIAL_LOG_DEBUG, "roblox", "flags loaded (%lld bytes)",
                buf ? static_cast<long long>(buf->capacity) : -1LL);
    }
    static void onAppReady(ENV*, Object*, std::shared_ptr<String> s) {
        cordial_logf(CORDIAL_LOG_INFO, "roblox", "app ready: %s", s ? s->c_str() : "");
        if (s && std::string(s->c_str()) == "Home") cordial_note_home_ready();
    }

    // The experience lifecycle. On Android the app listens for these; unanswered,
    // each is an unresolved symbol. Whether answering them bears on the 304
    // disconnect is **not established**: they are `void` notifications, so
    // receiving them is all there is to do.
    static void onExperienceStart(ENV*, Object*) {
        cordial_logf(CORDIAL_LOG_INFO, "roblox", "experience start");
        cordial_note_experience_start();
    }
    static void onGameLoaded(ENV*, Object*, jlong place_id) {
        cordial_logf(CORDIAL_LOG_INFO, "roblox", "game loaded: place %lld",
                static_cast<long long>(place_id));
        // The same counter `gameLoadedCallback` bumps, for the join watchdog.
        // Both callbacks mean the join completed and different builds have been
        // seen to call different ones, so the watchdog waits on either.
        cordial_note_game_loaded(static_cast<long long>(place_id));
        if (place_id == 0) cordial_note_app_loaded();
    }
    /// The argument is a session identifier, not a credential — but this
    /// boundary is next to the one that carries `.ROBLOSECURITY`, so it is
    /// counted rather than printed. A log line is a file somebody pastes into
    /// an issue.
    static void onDidLogInReceived(ENV*, Object*, std::shared_ptr<String> s) {
        cordial_logf(CORDIAL_LOG_INFO, "roblox", "logged in (%zu bytes, not shown)",
                s ? s->length() : 0u);
    }
    static void onScreenOrientationChanged(ENV*, Object*, jint orientation,
                                           jboolean locked) {
        cordial_logf(CORDIAL_LOG_DEBUG, "roblox", "orientation %d (locked: %s)",
                static_cast<int>(orientation), locked ? "yes" : "no");
    }

    /// The rest of the dex's `gameActivity_*` callbacks. Each is answered because
    /// libjnivm hands the engine a placeholder for a name it has no hook for, and
    /// the engine's template logs `FATAL: Java exception occurred in JNI call` if
    /// one throws. `onEngineInitialized` shares a call template with
    /// `onFlagsFailed` (flag-init.md §3); whether answering it changes that
    /// verdict is not established.
    static void onEngineInitialized(ENV*, Object*) {
        cordial_logf(CORDIAL_LOG_DEBUG, "roblox", "engine initialised");
    }
    static void onDidLogOutReceived(ENV*, Object*) {
        cordial_logf(CORDIAL_LOG_INFO, "roblox", "logged out");
    }
    static void onDidSwitchAccountReceived(ENV*, Object*) {
        cordial_logf(CORDIAL_LOG_INFO, "roblox", "account switched");
    }
    static void onLuaAppDidReturn(ENV*, Object*) {
        cordial_logf(CORDIAL_LOG_DEBUG, "roblox", "lua app returned");
    }
    static void onRestartLuaApp(ENV*, Object*) {
        cordial_logf(CORDIAL_LOG_INFO, "roblox", "lua app restart requested");
    }
    static void onScanQrCode(ENV*, Object*) {
        cordial_logf(CORDIAL_LOG_WARN, "roblox", "QR scan requested (Cordial has no camera yet)");
    }
    /// Counted, not printed, for the same reason as `onDidLogInReceived`: this
    /// carries a sign-up identifier and log files end up in issues.
    static void onDidSignUp(ENV*, Object*, std::shared_ptr<String> s) {
        cordial_logf(CORDIAL_LOG_INFO, "roblox", "signed up (%zu bytes, not shown)",
                s ? s->length() : 0u);
    }
    static void onGameStreamingStatusChanged(ENV*, Object*, std::shared_ptr<String> s) {
        cordial_logf(CORDIAL_LOG_DEBUG, "roblox", "game streaming status: %s", s ? s->c_str() : "");
    }
    static void onScreenshotReady(ENV*, Object*, std::shared_ptr<String> s) {
        cordial_logf(CORDIAL_LOG_DEBUG, "roblox", "screenshot ready: %s", s ? s->c_str() : "");
    }
    static void onMotionEventListening(ENV*, Object*, std::shared_ptr<String> s) {
        cordial_logf(CORDIAL_LOG_DEBUG, "roblox", "motion event listening: %s", s ? s->c_str() : "");
    }
    static void onExperienceStop(ENV*, Object*, jdouble seconds) {
        cordial_logf(CORDIAL_LOG_INFO, "roblox", "experience stop (%.3f s)",
                static_cast<double>(seconds));
    }
    static void setAppUpgradeStatus(ENV*, Object*, jint status, jint flags,
                                    std::shared_ptr<String> a, std::shared_ptr<String> b) {
        cordial_logf(CORDIAL_LOG_DEBUG, "roblox", "app upgrade status %d/%d %s %s",
                static_cast<int>(status), static_cast<int>(flags),
                a ? a->c_str() : "", b ? b->c_str() : "");
    }

    static void Register(ENV* env) {
        env->GetClass<NativeHelper>("com/roblox/client/startup/NativeHelper");
        auto c = env->GetClass("com/roblox/client/startup/NativeHelper");
        c->HookInstanceFunction(env, "gameActivity_onFlagsFailed", &NativeHelper::onFlagsFailed);
        c->HookInstanceFunction(env, "gameActivity_onFlagsLoaded", &NativeHelper::onFlagsLoaded);
        c->HookInstanceFunction(env, "gameActivity_onAppReady", &NativeHelper::onAppReady);
        c->HookInstanceFunction(env, "gameActivity_onExperienceStart", &NativeHelper::onExperienceStart);
        c->HookInstanceFunction(env, "gameActivity_onGameLoaded", &NativeHelper::onGameLoaded);
        c->HookInstanceFunction(env, "gameActivity_onDidLogInReceived", &NativeHelper::onDidLogInReceived);
        c->HookInstanceFunction(env, "gameActivity_onScreenOrientationChanged",
                                &NativeHelper::onScreenOrientationChanged);
        c->HookInstanceFunction(env, "gameActivity_onEngineInitialized",
                                &NativeHelper::onEngineInitialized);
        c->HookInstanceFunction(env, "gameActivity_onDidLogOutReceived",
                                &NativeHelper::onDidLogOutReceived);
        c->HookInstanceFunction(env, "gameActivity_onDidSwitchAccountReceived",
                                &NativeHelper::onDidSwitchAccountReceived);
        c->HookInstanceFunction(env, "gameActivity_onLuaAppDidReturn",
                                &NativeHelper::onLuaAppDidReturn);
        c->HookInstanceFunction(env, "gameActivity_onRestartLuaApp",
                                &NativeHelper::onRestartLuaApp);
        c->HookInstanceFunction(env, "gameActivity_onScanQrCode",
                                &NativeHelper::onScanQrCode);
        c->HookInstanceFunction(env, "gameActivity_onDidSignUp",
                                &NativeHelper::onDidSignUp);
        c->HookInstanceFunction(env, "gameActivity_onGameStreamingStatusChanged",
                                &NativeHelper::onGameStreamingStatusChanged);
        c->HookInstanceFunction(env, "gameActivity_onScreenshotReady",
                                &NativeHelper::onScreenshotReady);
        c->HookInstanceFunction(env, "gameActivity_onMotionEventListening",
                                &NativeHelper::onMotionEventListening);
        c->HookInstanceFunction(env, "gameActivity_onExperienceStop",
                                &NativeHelper::onExperienceStop);
        c->HookInstanceFunction(env, "gameActivity_setAppUpgradeStatus",
                                &NativeHelper::setAppUpgradeStatus);
    }
};

/// `com.roblox.client.LocalStorageManager`
///
/// `getAllocatableBytes` is how the engine asks how much room it has before
/// building its content store; unresolved, it reads zero. **INFERRED** that
/// storage is gated on it.
///
/// `statvfs` on the working directory (the profile's), not `files_dir()`, so it
/// measures the filesystem the store would live on.
class LocalStorageManager : public Object {
public:
    static jlong getAllocatableBytes(ENV*, Object*) {
        struct statvfs vfs {};
        if (statvfs(".", &vfs) != 0) {
            // Reporting zero would be the lie that is suspected of causing this
            // in the first place, so say nothing is known by failing loudly in
            // the log rather than quietly claiming a full disk.
            cordial_logf(CORDIAL_LOG_WARN, "disk", "getAllocatableBytes: statvfs failed");
            return 0;
        }
        auto bytes = static_cast<jlong>(vfs.f_bavail) * static_cast<jlong>(vfs.f_frsize);
        return bytes;
    }

    static void Register(ENV* env) {
        env->GetClass<LocalStorageManager>("com/roblox/client/LocalStorageManager");
        auto c = env->GetClass("com/roblox/client/LocalStorageManager");
        // Instance, per the dex's own ACC_STATIC bit. An earlier commit moved
        // this to `Hook` after reading a JNI-trace line as evidence of a static
        // call -- `Call Member Function Class=java/lang/Class` -- but that logs
        // the *receiver object's* class, not how the method is bound, and the
        // same trace shows `Found symbol` for the instance hook right above it.
        // The hook was binding all along; the reading was wrong.
        c->HookInstanceFunction(env, "getAllocatableBytes",
                                &LocalStorageManager::getAllocatableBytes);
    }
};

/// `android.content.res.Resources`
///
/// Android's path to the screen is `activity.getResources().getDisplayMetrics()`,
/// not `activity.getDisplayMetrics()`. Hooking the Activity alone left
/// getResources returning null and the engine calling getDisplayMetrics on it.
class Resources : public Object {
public:
    std::shared_ptr<DisplayMetrics> getDisplayMetrics(ENV* env) {
        return DisplayMetrics::Create(env, g_width, g_height);
    }

    static std::shared_ptr<Resources> Create(ENV* env) {
        auto p = std::make_shared<Resources>();
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<Resources>("android/content/res/Resources");
        auto c = env->GetClass("android/content/res/Resources");
        c->HookInstanceFunction(env, "getDisplayMetrics", &Resources::getDisplayMetrics);
    }
};

std::shared_ptr<Object> make_resources(ENV* env) { return Resources::Create(env); }

/// `android.app.Activity`
///
/// Both parameter objects carry one, typed `Landroid/app/Activity;`, and it is
/// the only Activity the engine gets from the app-bridge path. Left null it
/// asks the null for its display metrics and stops.
class AndroidActivity : public Object {
public:
    std::shared_ptr<DisplayMetrics> getDisplayMetrics(ENV* env) {
        return DisplayMetrics::Create(env, g_width, g_height);
    }
    std::shared_ptr<Resources> getResources(ENV* env) { return Resources::Create(env); }

    static std::shared_ptr<AndroidActivity> Create(ENV* env) {
        auto p = std::make_shared<AndroidActivity>();
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<AndroidActivity>("android/app/Activity");
        auto c = env->GetClass("android/app/Activity");
        c->HookInstanceFunction(env, "getDisplayMetrics", &AndroidActivity::getDisplayMetrics);
        c->HookInstanceFunction(env, "getResources", &AndroidActivity::getResources);
    }
};

/// `CORDIAL_LOG=param_reads=trace`: name each `PlatformParams` and `DeviceParams`
/// field the engine reads off Cordial's own object, to tell "read and ignored"
/// from "never read" (docs/analysis/platform-identity.md §2e).
///
/// `DeviceParams` is the control: `deviceName` is known to arrive, because the
/// engine logs it, so a trace where those getters fire and the `PlatformParams`
/// ones do not is an answer and not a broken probe.
///
/// Off by default, and getter functions are registered only when on, so the probe
/// cannot change what an ordinary client does.
static bool trace_param_reads() {
    static const bool on = cordial_log_enabled(CORDIAL_LOG_TRACE, "param_reads");
    return on;
}

static void note_param_read(const char* klass, const char* field, const char* value = "") {
    cordial_logf(CORDIAL_LOG_TRACE, "param_reads", "%s.%s%s%s", klass, field, *value ? " = " : "", value);
}

/// `com.roblox.engine.jni.model.DeviceParams`
class DeviceParams : public Object {
public:
    std::shared_ptr<String> appBuildVariant, appVersion, country, deviceName, deviceSku;
    std::shared_ptr<String> displayResolution, manufacturer, networkType, osVersion;
    std::shared_ptr<String> socModel, testDeviceName;
    jboolean cpu64Bit = true;
    jboolean isChrome = false;
    jboolean isLowRamDevice = false;
    jint deviceTotalMemoryMB = 8192;
    jint displayPhysicalWidthPixels = 1280;
    jint displayPhysicalHeightPixels = 720;
    jint largeMemoryClass = 512;
    jint memoryClass = 256;
    jlong lowMemoryKillerBackgroundAppThreshold = 0;
    jlong lowMemoryKillerForegroundAppThreshold = 0;

    static std::shared_ptr<DeviceParams> Create(ENV* env, int width, int height) {
        auto p = std::make_shared<DeviceParams>();
        p->appBuildVariant = S("release");
        p->appVersion = S("");
        p->country = S(host_locale().country.c_str());
        p->deviceName = S("Cordial");
        p->deviceSku = S("cordial");
        p->manufacturer = S("Cordial");
        p->socModel = S("cordial");
        // The API *level*, not the release name. The engine logs it as `Android API <n>` and
        // gates on it: at 15 it refused Vulkan with "Android version is too old". Only this
        // field moves that; `ro.build.version.sdk` and `android_get_device_api_level()` do
        // not.
        //
        // Left at "33" whatever `device_identity()` says: it is a compatibility gate, and
        // there is no captured value for a PC-presenting client.
        p->osVersion = S("33");
        p->testDeviceName = S("");
        // Reported as "not on a metered mobile connection". The engine uses this
        // to decide how aggressively to stream assets.
        p->networkType = S("WIFI");
        char res[64];
        snprintf(res, sizeof(res), "%dx%d", width, height);
        p->displayResolution = S(res);
        p->displayPhysicalWidthPixels = width;
        p->displayPhysicalHeightPixels = height;
        // Prime the class. Without this the object reaches Roblox with a null
        // clazz, GetObjectClass falls back to FindClass("Invalid"), and every
        // field read against it returns nothing.
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<DeviceParams>("com/roblox/engine/jni/model/DeviceParams");
        auto c = env->GetClass("com/roblox/engine/jni/model/DeviceParams");
        if (trace_param_reads()) {
            // The control. `deviceName` is the one parameter field with a
            // standing, independent proof that it reaches the engine — it comes
            // back out in `[FLog::Graphics] Vulkan Android Device: Cordial` —
            // so if this getter does not fire either, the probe is broken and
            // the run says nothing about PlatformParams.
            c->HookInstanceGetterFunction(env, "deviceName",
                                          [](Object* o) -> std::shared_ptr<String> {
                note_param_read("DeviceParams", "deviceName");
                return o ? static_cast<DeviceParams*>(o)->deviceName : nullptr;
            });
            c->HookInstanceGetterFunction(env, "osVersion",
                                          [](Object* o) -> std::shared_ptr<String> {
                note_param_read("DeviceParams", "osVersion");
                return o ? static_cast<DeviceParams*>(o)->osVersion : nullptr;
            });
            c->HookInstanceGetterFunction(env, "country",
                                          [](Object* o) -> std::shared_ptr<String> {
                auto value = o ? static_cast<DeviceParams*>(o)->country : nullptr;
                note_param_read("DeviceParams", "country", value ? value->c_str() : "null");
                return value;
            });
#define F(name) c->HookInstance(env, #name, &DeviceParams::name)
            F(appBuildVariant); F(appVersion); F(deviceSku);
            F(displayResolution); F(manufacturer); F(networkType);
            F(socModel); F(testDeviceName); F(cpu64Bit); F(isChrome); F(isLowRamDevice);
            F(deviceTotalMemoryMB); F(displayPhysicalWidthPixels); F(displayPhysicalHeightPixels);
            F(largeMemoryClass); F(memoryClass);
            F(lowMemoryKillerBackgroundAppThreshold); F(lowMemoryKillerForegroundAppThreshold);
#undef F
            return;
        }
#define F(name) c->HookInstance(env, #name, &DeviceParams::name)
        F(appBuildVariant); F(appVersion); F(country); F(deviceName); F(deviceSku);
        F(displayResolution); F(manufacturer); F(networkType); F(osVersion);
        F(socModel); F(testDeviceName); F(cpu64Bit); F(isChrome); F(isLowRamDevice);
        F(deviceTotalMemoryMB); F(displayPhysicalWidthPixels); F(displayPhysicalHeightPixels);
        F(largeMemoryClass); F(memoryClass);
        F(lowMemoryKillerBackgroundAppThreshold); F(lowMemoryKillerForegroundAppThreshold);
#undef F
    }
};

/// `com.roblox.engine.jni.model.PlatformParams`
class PlatformParams : public Object {
public:
    std::shared_ptr<String> assetFolderPath;
    jfloat dpiScale = 1.0f;
    jboolean isKeyboardDevice = true;
    jboolean isMouseDevice = true;
    jboolean isTouchDevice = false;
    jint viewportWidthMm = 338;
    jint viewportHeightMm = 190;

    static std::shared_ptr<PlatformParams> Create(ENV* env, const char* assets, int width, int height) {
        auto p = std::make_shared<PlatformParams>();
        p->assetFolderPath = S(assets);
        // Only one third of this is load-bearing. `isTouchDevice` is read —
        // twice per cold start, measured — so it is the one the engine
        // genuinely learns from. `isKeyboardDevice` and `isMouseDevice` are
        // **never read at all**, so they are documentation rather than
        // configuration: true is what is honest about a host with a keyboard
        // and a mouse on its seat, and the engine has never asked. Do not reach
        // for these two when input misbehaves; they cannot be the cause.
        p->isKeyboardDevice = true;
        p->isMouseDevice = true;
        // The headset is the input device under the Quest identity: its
        // controllers, through OpenXR. Never read either way (above), so this
        // keeps the identity's fields agreeing rather than changing input.
        if (device_identity() == DeviceIdentity::MetaQuest) {
            p->isKeyboardDevice = false;
            p->isMouseDevice = false;
        }
        // Was a hardcoded `false`, which was true of every machine this has
        // been developed on and false of the ones the client is for. It now
        // reports what the display backend found on the seat, with
        // `CORDIAL_INPUT_TOUCH` overriding it either way — see
        // `android::input::report_touchscreen`, which resolves both into the
        // single answer stored here.
        p->isTouchDevice = cordial::host_has_touchscreen() ? JNI_TRUE : JNI_FALSE;
        // Roblox lays its UI out in dp and picks image-asset resolutions from
        // this. At 1.0 it builds the interface for a low-density phone, which
        // is why the app shell looks coarse on a desktop panel. It has to move
        // together with the surface size; raising this alone is what made a
        // past density experiment wreck the layout.
        p->dpiScale = g_scale;
        // Physical size at roughly 96 DPI, which is what a desktop display is.
        // A phone's 400+ DPI here would make the engine scale its UI for a
        // screen held at arm's length. `width`/`height` are physical pixels
        // now, so the physical density -- 96 DPI times the output scale -- is
        // the divisor that keeps the millimetres this reports unchanged.
        p->viewportWidthMm = static_cast<jint>(width * 25.4 / (96.0 * g_scale));
        p->viewportHeightMm = static_cast<jint>(height * 25.4 / (96.0 * g_scale));
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<PlatformParams>("com/roblox/engine/jni/model/PlatformParams");
        auto c = env->GetClass("com/roblox/engine/jni/model/PlatformParams");
        if (trace_param_reads()) {
            // Same values, read through a function so the read itself is
            // observable. The three peripheral booleans are the ones the
            // question is about; dpiScale rides along because it is the one
            // PlatformParams field with an independent report of having reached
            // the engine (docs/analysis/log-platform.md's density work), so it doubles as a
            // second control inside this same object.
            c->HookInstanceGetterFunction(env, "isKeyboardDevice", [](Object* o) -> jboolean {
                note_param_read("PlatformParams", "isKeyboardDevice");
                return o ? static_cast<PlatformParams*>(o)->isKeyboardDevice : JNI_FALSE;
            });
            c->HookInstanceGetterFunction(env, "isMouseDevice", [](Object* o) -> jboolean {
                note_param_read("PlatformParams", "isMouseDevice");
                return o ? static_cast<PlatformParams*>(o)->isMouseDevice : JNI_FALSE;
            });
            c->HookInstanceGetterFunction(env, "isTouchDevice", [](Object* o) -> jboolean {
                note_param_read("PlatformParams", "isTouchDevice");
                return o ? static_cast<PlatformParams*>(o)->isTouchDevice : JNI_FALSE;
            });
            c->HookInstanceGetterFunction(env, "dpiScale", [](Object* o) -> jfloat {
                note_param_read("PlatformParams", "dpiScale");
                return o ? static_cast<PlatformParams*>(o)->dpiScale : 1.0f;
            });
#define F(name) c->HookInstance(env, #name, &PlatformParams::name)
            F(assetFolderPath); F(viewportWidthMm); F(viewportHeightMm);
#undef F
            return;
        }
#define F(name) c->HookInstance(env, #name, &PlatformParams::name)
        F(assetFolderPath); F(dpiScale); F(isKeyboardDevice); F(isMouseDevice);
        F(isTouchDevice); F(viewportWidthMm); F(viewportHeightMm);
#undef F
    }
};

/// `com.roblox.engine.jni.autovalue.InitParams`
class InitParams : public Object {
public:
    std::shared_ptr<String> baseURL, buildVariant, userAgent;
    std::shared_ptr<DeviceParams> deviceParams;
    std::shared_ptr<PlatformParams> platformParams;
    std::shared_ptr<AndroidActivity> vrContext;
    jboolean isPotato = false;
    jboolean isTablet = false;
    jboolean isVrDevice = false;


    // AutoValue generates accessor methods, so the engine calls
    // `initParams.platformParams()` rather than reading a field. These are the
    // methods; the field hooks above stay for anything that does read directly.
    std::shared_ptr<DeviceParams> get_deviceParams(ENV*) { return deviceParams; }
    std::shared_ptr<PlatformParams> get_platformParams(ENV*) { return platformParams; }
    std::shared_ptr<String> get_baseURL(ENV*) { return baseURL; }
    std::shared_ptr<String> get_buildVariant(ENV*) { return buildVariant; }
    std::shared_ptr<String> get_userAgent(ENV*) { return userAgent; }
    jboolean get_isPotato(ENV*) { return isPotato; }
    jboolean get_isTablet(ENV*) { return isTablet; }
    jboolean get_isVrDevice(ENV*) { return isVrDevice; }
    std::shared_ptr<AndroidActivity> get_vrContext(ENV*) { return vrContext; }
    /// What a pioneer place is, nothing here knows. Zero is "no place", and
    /// what an unanswered call already returned.
    jlong get_pioneerPlaceId(ENV*) { return 0; }

    static std::shared_ptr<InitParams> Create(ENV* env, const char* assets, int width, int height) {
        auto p = std::make_shared<InitParams>();
        // Android passes no base URL (`setBaseUrl() null`) and its engine settles
        // on `https://www.roblox.com/`, with the slash, as the capture in
        // docs/traces/waydroid-roblox-startup.log.gz shows. Handed the bare form,
        // this client's engine logged it without the slash (#2); with the slash
        // the `The base url is` line matches the capture.
        p->baseURL = S(kBaseUrl);
        p->buildVariant = S("release");
        // See `build_user_agent`. The literal that used to be here was
        // invented, and the comment beside it claimed the opposite.
        //
        // Printed unconditionally, same reasoning `graphics.rs`'s `report()`
        // gives for doing the same thing there: this is the one line that
        // makes the switch's own doc comment's claim checkable against a run
        // rather than only against the source, and the User-Agent itself
        // never appears in Cordial's own logs or the engine's FLog output --
        // it goes out on the wire, not into anything grep can reach here.
        // The platform name is printed with the rest because it is answered
        // from `android_classes.cpp`, and a run is the only place the two can
        // be seen to agree; `CORDIAL_PLATFORM_NAME` shows up here too.
        const char* platform_name();  // native/android_classes.cpp
        std::string ua = build_user_agent();
        cordial_logf(CORDIAL_LOG_INFO, "startup",
                "device identity: %s (isTablet=%s, platform=%s, User-Agent: %s)",
                device_identity_label(),
                device_identity() == DeviceIdentity::AndroidTablet ? "true" : "false",
                platform_name(), ua.c_str());
        p->userAgent = S(ua.c_str());
        p->deviceParams = DeviceParams::Create(env, width, height);
        p->platformParams = PlatformParams::Create(env, assets, width, height);
        // "Potato" is Roblox's own name for a device below the quality floor.
        p->isPotato = false;
        // **True only under `android-tablet`, the one field in this file that asserts a mobile
        // form factor.** Tablet rather than phone agrees with the XLARGE reported through
        // AConfiguration. It stays false under `pc-windows-11`, which says `Desktop`, and
        // under `roblox-app`, which claims no form factor. **`roblox-app` is not a request for
        // mobile-tier graphics.**
        p->isTablet = device_identity() == DeviceIdentity::AndroidTablet;
        // True for the Quest build, which only ever runs here behind an
        // OpenXR session (`cordial-run --guest-arm64` sets CORDIAL_VR_DEVICE).
        // It is what picks the app shell's place: false loads
        // `places/Mobile.rbxl`, whose sky is six faces of a 16x16 white
        // image, so the VR menu floated in a white void; true loads
        // `places/Maquettes.rbxl`, the Quest's own environment. Measured on
        // Monado 2026-09-30, with and without `initMaquettesSDK`, which does
        // not affect the choice. `CORDIAL_VR_DEVICE=0` is the control.
        const char* vr = getenv("CORDIAL_VR_DEVICE");
        p->isVrDevice = vr && strcmp(vr, "0") != 0;
        p->vrContext = AndroidActivity::Create(env);
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<InitParams>("com/roblox/engine/jni/autovalue/InitParams");
        auto c = env->GetClass("com/roblox/engine/jni/autovalue/InitParams");
#define F(name) c->HookInstance(env, #name, &InitParams::name)
        F(baseURL); F(buildVariant); F(userAgent); F(deviceParams); F(platformParams);
        F(vrContext); F(isPotato); F(isTablet); F(isVrDevice);
#undef F
        // AutoValue exposes the fields through accessors as well, and the engine
        // uses whichever the generated class provided.
#define G(name) c->HookInstanceFunction(env, #name, &InitParams::get_##name)
        G(baseURL); G(buildVariant); G(userAgent); G(deviceParams); G(platformParams);
        G(isPotato); G(isTablet); G(isVrDevice); G(vrContext); G(pioneerPlaceId);
#undef G
    }
};

/// `com.roblox.engine.jni.autovalue.StartAppParams`
///
/// What actually delivers the surface. `nativeAppBridgeV2StartAppWithParams`
/// takes one of these and its `surface` field is the window the engine renders
/// into — a completely separate path from AGDK's `onSurfaceCreatedNative`
/// lifecycle, which disassembly shows structurally cannot produce a frame here.
class StartAppParams : public Object {
public:
    std::shared_ptr<String> appStarterPlace, appStarterScript, selectedTheme, username;
    std::shared_ptr<PlatformParams> platformParams;
    std::shared_ptr<AppSurface> surface;
    std::shared_ptr<AndroidActivity> vrContext;
    jlong appUserId = 0;
    jboolean isUnder13 = false;
    jint membershipType = 0;


    std::shared_ptr<PlatformParams> get_platformParams(ENV*) { return platformParams; }
    std::shared_ptr<AppSurface> get_surface(ENV*) { return surface; }
    std::shared_ptr<AndroidActivity> get_vrContext(ENV*) { return vrContext; }
    std::shared_ptr<String> get_appStarterPlace(ENV*) { return appStarterPlace; }
    std::shared_ptr<String> get_appStarterScript(ENV*) { return appStarterScript; }
    std::shared_ptr<String> get_selectedTheme(ENV*) { return selectedTheme; }
    std::shared_ptr<String> get_username(ENV*) { return username; }
    jlong get_appUserId(ENV*) { return appUserId; }
    jboolean get_isUnder13(ENV*) { return isUnder13; }
    jint get_membershipType(ENV*) { return membershipType; }

    static std::shared_ptr<StartAppParams> Create(ENV* env, const char* assets, int width,
                                                  int height,
                                                  std::shared_ptr<AppSurface> surface) {
        auto p = std::make_shared<StartAppParams>();
        // Empty starter place and script mean "the default app shell" rather than
        // a specific experience. Naming one here would launch straight into a
        // game, which is not what a cold start does.
        p->appStarterPlace = S("");
        p->appStarterScript = S("");
        p->selectedTheme = S("Dark");
        p->platformParams = PlatformParams::Create(env, assets, width, height);
        p->surface = std::move(surface);
        // The four identity fields, from the account `DID_LOG_IN` named, or the signed-out
        // values.
        //
        // The engine asks only once, inside `nativeAppBridgeV2StartAppWithParams`, so the
        // identity has to be restored before that call
        // (`crates/cordial-runtime/src/identity.rs` does it at startup). Signed-out values
        // with a good cookie land on Landing (docs/design/sign-in.md §9).
        p->username = S(identity_username().c_str());
        p->appUserId = identity_user_id();
        p->isUnder13 = identity_is_under13();
        p->membershipType = identity_membership_type();
        cordial_logf(CORDIAL_LOG_INFO, "startup", "app start as %s",
                identity_known() ? "a signed-in user" : "nobody signed in");
        p->vrContext = AndroidActivity::Create(env);
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<StartAppParams>("com/roblox/engine/jni/autovalue/StartAppParams");
        auto c = env->GetClass("com/roblox/engine/jni/autovalue/StartAppParams");
#define F(name) c->HookInstance(env, #name, &StartAppParams::name)
        F(appStarterPlace); F(appStarterScript); F(selectedTheme); F(username);
        F(platformParams); F(surface); F(vrContext); F(appUserId); F(isUnder13);
        F(membershipType);
#undef F
#define G(name) c->HookInstanceFunction(env, #name, &StartAppParams::get_##name)
        G(appStarterPlace); G(appStarterScript); G(selectedTheme); G(username);
        G(platformParams); G(surface); G(vrContext); G(appUserId); G(isUnder13);
        G(membershipType);
#undef G
    }
};

/// What `cordial_appbridge_start_game` is handed: the fields of one
/// `Game.launch` payload, already parsed on the Rust side
/// (`crates/cordial-runtime/src/game_launch.rs`). Strings are never null; a
/// key the payload did not carry arrives as "".
struct StartGameFields {
    const char* accessCode;
    const char* callId;
    const char* eventId;
    const char* gameId;
    const char* gameIdToExclude;
    const char* gameJoinContext;
    const char* isoContext;
    const char* joinAttemptId;
    const char* joinAttemptOrigin;
    const char* launchData;
    const char* linkCode;
    const char* referralPage;
    const char* reservedServerAccessCode;
    int64_t placeId;
    int64_t conversationId;
    int64_t referredByPlayerId;
    int32_t joinRequestType;
};

/// `com.roblox.engine.jni.autovalue.StartGameParams`
///
/// The Game half's counterpart of `StartAppParams`, for
/// `nativeAppBridgeV2StartGameWithParam`. On Android, `ActivityNativeMain`
/// subscribes to the app shell's `Game.launch` and an `ExperienceSession`
/// builds one of these from the payload (docs/vr/play-button.md). The field
/// list is the dex's own accessor list; every value comes from the payload,
/// from the signed-in identity `StartAppParams` already carries, or from the
/// same surface and parameter objects the app half was given.
///
/// Every getter names itself on stderr when the engine calls it. The call is
/// made once per join, and which of these the engine reads is the evidence
/// for whether the defaults below matter.
class StartGameParams : public Object {
public:
    std::shared_ptr<String> accessCode, callId, eventId, gameId, gameIdToExclude, gameJoinContext,
        isoContext, joinAttemptId, joinAttemptOrigin, launchData, linkCode, referralPage,
        reservedServerAccessCode, username;
    std::shared_ptr<DeviceParams> deviceParams;
    std::shared_ptr<PlatformParams> platformParams;
    std::shared_ptr<AppSurface> surface;
    std::shared_ptr<AndroidActivity> vrContext;
    jlong placeId = 0, conversationId = 0, referredByPlayerId = 0, userId = 0;
    jint joinRequestType = 0;
    jboolean isUnder13 = false;

#define READ(name) cordial_logf(CORDIAL_LOG_DEBUG, "startup", "StartGameParams read: %s", #name)
    std::shared_ptr<String> get_accessCode(ENV*) { READ(accessCode); return accessCode; }
    std::shared_ptr<String> get_callId(ENV*) { READ(callId); return callId; }
    std::shared_ptr<String> get_eventId(ENV*) { READ(eventId); return eventId; }
    std::shared_ptr<String> get_gameId(ENV*) { READ(gameId); return gameId; }
    std::shared_ptr<String> get_gameIdToExclude(ENV*) { READ(gameIdToExclude); return gameIdToExclude; }
    std::shared_ptr<String> get_gameJoinContext(ENV*) { READ(gameJoinContext); return gameJoinContext; }
    std::shared_ptr<String> get_isoContext(ENV*) { READ(isoContext); return isoContext; }
    std::shared_ptr<String> get_joinAttemptId(ENV*) { READ(joinAttemptId); return joinAttemptId; }
    std::shared_ptr<String> get_joinAttemptOrigin(ENV*) { READ(joinAttemptOrigin); return joinAttemptOrigin; }
    std::shared_ptr<String> get_launchData(ENV*) { READ(launchData); return launchData; }
    std::shared_ptr<String> get_linkCode(ENV*) { READ(linkCode); return linkCode; }
    std::shared_ptr<String> get_referralPage(ENV*) { READ(referralPage); return referralPage; }
    std::shared_ptr<String> get_reservedServerAccessCode(ENV*) { READ(reservedServerAccessCode); return reservedServerAccessCode; }
    std::shared_ptr<String> get_username(ENV*) { READ(username); return username; }
    std::shared_ptr<DeviceParams> get_deviceParams(ENV*) { READ(deviceParams); return deviceParams; }
    std::shared_ptr<PlatformParams> get_platformParams(ENV*) { READ(platformParams); return platformParams; }
    std::shared_ptr<AppSurface> get_surface(ENV*) { READ(surface); return surface; }
    std::shared_ptr<AndroidActivity> get_vrContext(ENV*) { READ(vrContext); return vrContext; }
    jlong get_placeId(ENV*) { READ(placeId); return placeId; }
    jlong get_conversationId(ENV*) { READ(conversationId); return conversationId; }
    jlong get_referredByPlayerId(ENV*) { READ(referredByPlayerId); return referredByPlayerId; }
    jlong get_userId(ENV*) { READ(userId); return userId; }
    jint get_joinRequestType(ENV*) { READ(joinRequestType); return joinRequestType; }
    jboolean get_isUnder13(ENV*) { READ(isUnder13); return isUnder13; }
#undef READ

    static std::shared_ptr<StartGameParams> Create(ENV* env, const char* assets, int width,
                                                   int height, const StartGameFields& f) {
        auto p = std::make_shared<StartGameParams>();
        p->accessCode = S(f.accessCode);
        p->callId = S(f.callId);
        p->eventId = S(f.eventId);
        p->gameId = S(f.gameId);
        p->gameIdToExclude = S(f.gameIdToExclude);
        p->gameJoinContext = S(f.gameJoinContext);
        p->isoContext = S(f.isoContext);
        p->joinAttemptId = S(f.joinAttemptId);
        p->joinAttemptOrigin = S(f.joinAttemptOrigin);
        p->launchData = S(f.launchData);
        p->linkCode = S(f.linkCode);
        p->referralPage = S(f.referralPage);
        p->reservedServerAccessCode = S(f.reservedServerAccessCode);
        p->placeId = f.placeId;
        p->conversationId = f.conversationId;
        p->referredByPlayerId = f.referredByPlayerId;
        p->joinRequestType = f.joinRequestType;
        // The same identity source `StartAppParams` reads, so the two halves
        // cannot disagree about who is playing.
        p->username = S(identity_username().c_str());
        p->userId = identity_user_id();
        p->isUnder13 = identity_is_under13();
        p->deviceParams = DeviceParams::Create(env, width, height);
        p->platformParams = PlatformParams::Create(env, assets, width, height);
        // One surface for both halves: Cordial has one window, and under XR the
        // engine draws into OpenXR swapchains rather than into this at all.
        p->surface = AppSurface::Create(env);
        p->vrContext = AndroidActivity::Create(env);
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<StartGameParams>("com/roblox/engine/jni/autovalue/StartGameParams");
        auto c = env->GetClass("com/roblox/engine/jni/autovalue/StartGameParams");
#define F(name) c->HookInstance(env, #name, &StartGameParams::name)
        F(accessCode); F(callId); F(eventId); F(gameId); F(gameIdToExclude); F(gameJoinContext);
        F(isoContext); F(joinAttemptId); F(joinAttemptOrigin); F(launchData); F(linkCode);
        F(referralPage); F(reservedServerAccessCode); F(username); F(deviceParams);
        F(platformParams); F(surface); F(vrContext); F(placeId); F(conversationId);
        F(referredByPlayerId); F(userId); F(joinRequestType); F(isUnder13);
#undef F
#define G(name) c->HookInstanceFunction(env, #name, &StartGameParams::get_##name)
        G(accessCode); G(callId); G(eventId); G(gameId); G(gameIdToExclude); G(gameJoinContext);
        G(isoContext); G(joinAttemptId); G(joinAttemptOrigin); G(launchData); G(linkCode);
        G(referralPage); G(reservedServerAccessCode); G(username); G(deviceParams);
        G(platformParams); G(surface); G(vrContext); G(placeId); G(conversationId);
        G(referredByPlayerId); G(userId); G(joinRequestType); G(isUnder13);
#undef G
    }
};




std::shared_ptr<Object> make_display_metrics(ENV* env) {
    return DisplayMetrics::Create(env, g_width, g_height);
}

/// Hook `getResources` onto the Activity classes registered elsewhere.
///
/// Typed here rather than in game_activity.cpp because libjnivm binds by the JNI
/// descriptor it derives from the C++ signature: a `shared_ptr<Object>` return
/// becomes `Ljava/lang/Object;`, which never matches the
/// `()Landroid/content/res/Resources;` Roblox asks for. The hook registers
/// happily and is simply never called.
static std::shared_ptr<Resources> activity_get_resources(ENV* env, Object*) {
    return Resources::Create(env);
}

/// The engine reaches its own status channel through the Activity:
/// `activity.getNativeHelper().gameActivity_onFlagsFailed()`. A null helper here
/// means the failure report itself crashes, which is how the verdict stayed
/// invisible.
static std::shared_ptr<NativeHelper> activity_get_native_helper(ENV* env, Object*) {
    auto p = std::make_shared<NativeHelper>();
    to_jni(env, p);
    return p;
}

static void hook_activity_resources(ENV* env, const char* klass) {
    auto c = env->GetClass(klass);
    if (c) {
        c->HookInstanceFunction(env, "getResources", &activity_get_resources);
        c->HookInstanceFunction(env, "getNativeHelper", &activity_get_native_helper);
    }
}

std::shared_ptr<Object> make_configuration(ENV* env) {
    return Configuration::Create(env, g_width, g_height);
}

void register_init_params_classes(ENV* env) {
    JavaLocale::Register(env);
    LocaleList::Register(env);
    JavaMap::Register(env);
    JavaList::Register(env);
    NativeFlagsInitResult::Register(env);
    JSONObject::Register(env);
    ClientLocalFlags::Register(env);
    NativeHelper::Register(env);
    LocalStorageManager::Register(env);
    DisplayMetrics::Register(env);
    AppSurface::Register(env);
    Resources::Register(env);
    Configuration::Register(env);
    Insets::Register(env);
    // `Point` before `DeviceUtils`, which returns one -- the ordering that
    // `Insets::Declare` exists for, applied before it can bite again.
    Point::Register(env);
    DeviceUtils::Register(env);
    WindowInsetsCompatType::Register(env);
    AndroidActivity::Register(env);
    if (auto cfg = env->GetClass("android/content/res/Configuration")) {
        cfg->HookInstanceFunction(env, "getLocales", &configuration_get_locales);
    }
    for (const char* k : {"com/google/androidgamesdk/GameActivity",
                          "com/roblox/client/startup/MainGameActivity",
                          "android/app/Activity"}) {
        hook_activity_resources(env, k);
    }
    DeviceParams::Register(env);
    PlatformParams::Register(env);
    InitParams::Register(env);
    StartAppParams::Register(env);
    StartGameParams::Register(env);
}

} // namespace cordial

extern "C" {

/// Call `MainGameActivity.nativeAppBridgeSetInitParams(InitParams)`.
int cordial_set_init_params(void* fn, const char* assets, int width, int height, char* err,
                            size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativeAppBridgeSetInitParams is not exported");
        return -1;
    }
    try {
        auto params = cordial::InitParams::Create(env, assets, width, height);
        auto activity = std::make_shared<jnivm::Object>();
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(),
                                   cordial::to_jni(env, activity),
                                   cordial::to_jni(env, params));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

} // extern "C"

extern "C" {

/// `JNIAAssetManagerSetup.initNative(AssetManager)` — a *static* native, so the
/// second argument is the class rather than an instance.
///
/// This is how the engine gets its asset manager. Without it the engine has no
/// way to read its own content, which is why nothing downstream ever starts:
/// no assets, no app shell, no reason to open a socket or draw a frame.
int cordial_asset_manager_init(void* fn, char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jclass, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or initNative is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/client/JNIAAssetManagerSetup");
        auto assets = std::make_shared<jnivm::Object>();
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(),
                                   cordial::to_jni(env, cls),
                                   cordial::to_jni(env, assets));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// `LocalStorageManager.initStorageManagerNativeV3(AssetManager, String, String)`
int cordial_storage_init(void* fn, const char* a, const char* b, char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jclass, jobject, jstring, jstring);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or the storage native is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/client/LocalStorageManager");
        auto assets = std::make_shared<jnivm::Object>();
        auto s1 = cordial::S_pub(a);
        auto s2 = cordial::S_pub(b);
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(),
                                   cordial::to_jni(env, cls),
                                   cordial::to_jni(env, assets),
                                   cordial::to_jni(env, s1),
                                   cordial::to_jni(env, s2));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// A static native on a named class taking one to three `String` arguments.
///
/// `NativeSettingsInterface` is where the app tells the engine which directories
/// it owns — `nativeSetFilesDirectory`, `nativeSetCacheDirectory`,
/// `nativeSetExternalDirectory`, `nativeSetBaseDataDirectories`. Cordial called
/// none of them, so the engine ran with those roots unset and resolved every
/// path it built from them against the working directory: `./appData`, `cache`,
/// `http`, `sounds`, `ContentProvider_<pid>`. The Waydroid capture shows the
/// real client using absolute paths under the app's own storage for all of them.
///
/// The signatures come from the shipping APK's own declarations, read out of the
/// dex — the host app's side of a contract Cordial is reimplementing.
int cordial_call_static_strings(void* fn, const char* class_name, const char* const* args,
                                size_t n, char* err, size_t err_len) {
    auto* env = cordial::process_env();
    if (!fn || !env || !class_name) {
        snprintf(err, err_len, "no JavaVM, or the native is not exported");
        return -1;
    }
    if (n > 3) {
        snprintf(err, err_len, "at most three string arguments are supported");
        return -1;
    }
    try {
        auto cls = env->GetClass(class_name);
        auto* jenv = env->GetJNIEnv();
        auto self = (jobject)cordial::to_jni(env, cls);
        jstring a[3] = {nullptr, nullptr, nullptr};
        std::shared_ptr<cordial::String> keep[3];
        for (size_t i = 0; i < n; ++i) {
            keep[i] = cordial::S_pub(args[i] ? args[i] : "");
            a[i] = (jstring)cordial::to_jni(env, keep[i]);
        }
        switch (n) {
            case 0:
                reinterpret_cast<void (*)(JNIEnv*, jobject)>(fn)(jenv, self);
                break;
            case 1:
                reinterpret_cast<void (*)(JNIEnv*, jobject, jstring)>(fn)(jenv, self, a[0]);
                break;
            case 2:
                reinterpret_cast<void (*)(JNIEnv*, jobject, jstring, jstring)>(fn)(
                    jenv, self, a[0], a[1]);
                break;
            default:
                reinterpret_cast<void (*)(JNIEnv*, jobject, jstring, jstring, jstring)>(fn)(
                    jenv, self, a[0], a[1], a[2]);
                break;
        }
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// A static native taking `(boolean, String)`.
///
/// `NativeGLInterface.setTaskSchedulerBackgroundMode(Z, Ljava/lang/String;)`. The
/// capture shows the real client calling it immediately before
/// `nativeAppBridgeV2StartApp`:
///
/// ```text
/// [FLog::AndroidGLView] rbx.datamodel: setTaskSchedulerBackgroundMode() enable:false context:ASMA.start
/// [FLog::JNIAppBridge] nativeAppBridgeV2StartApp:
/// ```
///
/// A task scheduler left in background mode is a scheduler that has been told
/// not to render.
int cordial_call_static_bool_string(void* fn, const char* class_name, int flag, const char* text,
                                    char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject, jboolean, jstring);
    auto* env = cordial::process_env();
    if (!fn || !env || !class_name) {
        snprintf(err, err_len, "no JavaVM, or the native is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass(class_name);
        auto s = cordial::S_pub(text ? text : "");
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(),
                                   (jobject)cordial::to_jni(env, cls),
                                   flag ? JNI_TRUE : JNI_FALSE,
                                   (jstring)cordial::to_jni(env, s));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// `NativeSettingsInterface.nativeSetDeviceInfo(DeviceParams)`.
///
/// The dedicated path for telling the engine what it is running on. Cordial only
/// ever delivered `DeviceParams` nested inside `InitParams`, and never called
/// this at all.
int cordial_set_device_info(void* fn, int width, int height, char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativeSetDeviceInfo is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeSettingsInterface");
        auto dev = cordial::DeviceParams::Create(env, width, height);
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(),
                                   (jobject)cordial::to_jni(env, cls),
                                   (jobject)cordial::to_jni(env, dev));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// `LocalStorageManager.initStorageManagerNativeV3(AssetManager, String, String)`:
/// initialises the engine's content store (`RbxStorage`). The prototype is from
/// `tools/dex_method.py`; guessing arity has crashed the client before.
///
/// The `AssetManager` is the empty object from `game_activity.cpp`: the native
/// side reaches assets through `AAssetManager_fromJava`, which resolves to
/// Cordial's process-wide manager, so it only has to exist and be the right class.
///
/// **What the two strings are is not established.** They get the files and cache
/// directories, matching the shape of `nativeSetBaseDataDirectories(files,
/// cache)`.
int cordial_init_storage_manager(void* fn, const char* a, const char* b, char* err,
                                 size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject, jobject, jstring, jstring);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or initStorageManagerNativeV3 is not exported");
        return -1;
    }
    try {
        // **An instance, not the class.** The dex declares `initStorageManagerNativeV3`
        // without ACC_STATIC, so JNI's second argument is `this`. Passing the `Class` object
        // throws nothing and returns success while handing the engine a receiver of the wrong
        // kind. mocktail passes a `NewObject` of `LocalStorageManager` here.
        auto cls = env->GetClass("com/roblox/client/LocalStorageManager");
        auto self = std::make_shared<jnivm::Object>();
        self->clazz = cls;
        auto am_cls = env->GetClass("android/content/res/AssetManager");
        auto am = std::make_shared<jnivm::Object>();
        am->clazz = am_cls;
        auto sa = cordial::S_pub(a ? a : "");
        auto sb = cordial::S_pub(b ? b : "");
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(),
                                   (jobject)cordial::to_jni(env, self),
                                   (jobject)cordial::to_jni(env, am),
                                   (jstring)cordial::to_jni(env, sa),
                                   (jstring)cordial::to_jni(env, sb));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// A native taking only `(JNIEnv*, jobject)` — `nativeRetryInit`.
int cordial_call_bare(void* fn, char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or the native is not exported");
        return -1;
    }
    try {
        auto obj = std::make_shared<jnivm::Object>();
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(), cordial::to_jni(env, obj));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// A static, zero-argument native returning `boolean` — specifically added to
/// observe `NativeSettingsInterface.nativeIsLuaLoginEnabled()`'s own verdict,
/// diagnostic-only instrumentation for `docs/design/sign-in.md`. This does not
/// drive any UI or enter any credentials; it only reads the engine's boolean
/// answer. Mirrors `cordial_call_static_strings`'s convention: a static
/// native's receiver is the `Class` object itself, per JNI.
int cordial_call_static_bare_bool(void* fn, const char* class_name, int* out_result,
                                   char* err, size_t err_len) {
    using Call = jboolean (*)(JNIEnv*, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env || !class_name) {
        snprintf(err, err_len, "no JavaVM, or the native is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass(class_name);
        jboolean r = reinterpret_cast<Call>(fn)(env->GetJNIEnv(),
                                                 (jobject)cordial::to_jni(env, cls));
        if (out_result) {
            *out_result = r ? 1 : 0;
        }
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

} // extern "C"

extern "C" {

/// `FlagJniInterface.nativeInitializeNativeFlags(String[])`
///
/// This is what `bootstrapTheApp()` exists to reach. On Android the Kotlin
/// bootstrap fetches the flag set and passes it here; the engine then reports
/// back through `NativeHelper.gameActivity_onFlagsLoaded` or, failing that,
/// `gameActivity_onFlagsFailed` — and the second is what Cordial has been
/// getting, because nothing ever called this.
///
/// An empty array means "no overrides": the engine falls back to the defaults
/// compiled into it. That is the honest starting point — inventing flag values
/// would change engine behaviour in ways nothing here could account for.
int cordial_init_flags(void* fn, const char* settings_json, char* err, size_t err_len) {
    using Call = jobject (*)(JNIEnv*, jclass, jobjectArray);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativeInitializeNativeFlags is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/client/flags/FlagJniInterface");

        // The array is a list of flag *names to cache*, not a settings document: given
        // ClientSettings JSON, the engine calls `addBoolean` with the whole document as one
        // name. Flag values come from the engine's own load.
        //
        // The real client passes the 139 names listed, in order, in
        // `docs/traces/native-flag-names.txt`.
        //
        // `settings_json` is a newline-separated list of names. Blank lines are skipped so the
        // file can be edited by hand.
        std::vector<std::string> names;
        if (settings_json) {
            std::string all(settings_json);
            size_t pos = 0;
            while (pos <= all.size()) {
                size_t nl = all.find('\n', pos);
                if (nl == std::string::npos) nl = all.size();
                std::string one = all.substr(pos, nl - pos);
                while (!one.empty() && (one.back() == '\r' || one.back() == ' ')) one.pop_back();
                if (!one.empty()) names.push_back(one);
                if (nl == all.size()) break;
                pos = nl + 1;
            }
        }
        auto arr = std::make_shared<jnivm::Array<jnivm::String>>(names.size());
        for (size_t k = 0; k < names.size(); ++k) {
            (*arr)[k] = std::make_shared<jnivm::String>(names[k]);
        }
        reinterpret_cast<Call>(fn)(
            env->GetJNIEnv(),
            (jclass)cordial::to_jni(env, cls),
            (jobjectArray)cordial::to_jni(env, arr));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

} // extern "C"

extern "C" {

/// `NativeGLInterface.nativePassCurrentDisplayRefreshRate(F)V` and
/// `nativePassSupportedRefreshRates([F)V`: how a client tells the engine what its
/// display can do. Whether telling it changes anything is untested.
///
/// Which rate to report when a window spans two outputs is chosen in
/// `crates/cordial-runtime/src/refresh.rs`; these only carry the answer across.
int cordial_pass_current_refresh_rate(void* fn, float hz, char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jclass, jfloat);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativePassCurrentDisplayRefreshRate is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(), (jclass)cordial::to_jni(env, cls),
                                   static_cast<jfloat>(hz));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

int cordial_pass_supported_refresh_rates(void* fn, const float* rates, size_t count, char* err,
                                         size_t err_len) {
    using Call = void (*)(JNIEnv*, jclass, jfloatArray);
    auto* env = cordial::process_env();
    if (!fn || !env || (!rates && count)) {
        snprintf(err, err_len, "no JavaVM, or nativePassSupportedRefreshRates is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        auto arr = std::make_shared<jnivm::Array<jfloat>>(count);
        for (size_t i = 0; i < count; ++i) {
            (*arr)[i] = static_cast<jfloat>(rates[i]);
        }
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(), (jclass)cordial::to_jni(env, cls),
                                   (jfloatArray)cordial::to_jni(env, arr));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// `NativeGLInterface.readLocalFlags()`: the engine reads the flag defaults it has
/// bundled or cached on disk and returns them as a `ClientLocalFlags`. The app
/// only calls it from a startup path Cordial does not replicate; it takes no
/// arguments, so calling it directly forges nothing.
int cordial_read_local_flags(void* fn, char* err, size_t err_len) {
    using Call = jobject (*)(JNIEnv*, jclass);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or readLocalFlags is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(), (jclass)cordial::to_jni(env, cls));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

} // extern "C"

extern "C" {

/// `NativeGLInterface.nativeInitClientSettings(String, String, String)I`
///
/// On Android the app, not the engine, fetches `clientsettings.roblox.com` and
/// hands the response to the engine through this. Cordial is the app, so passing
/// it Roblox's real response is the legitimate interface: no stub, no forged
/// server.
///
/// The exact roles of the three strings are not established; they are passed
/// through as given so the caller can vary them and read the `int` back.
int cordial_init_client_settings(void* fn, const char* a, const char* b, const char* c,
                                 jint* out_result, char* err, size_t err_len) {
    using Call = jint (*)(JNIEnv*, jclass, jstring, jstring, jstring);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativeInitClientSettings is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        auto sa = cordial::S_pub(a ? a : "");
        auto sb = cordial::S_pub(b ? b : "");
        auto sc = cordial::S_pub(c ? c : "");
        jint result = reinterpret_cast<Call>(fn)(
            env->GetJNIEnv(),
            (jclass)cordial::to_jni(env, cls),
            (jstring)cordial::to_jni(env, sa),
            (jstring)cordial::to_jni(env, sb),
            (jstring)cordial::to_jni(env, sc));
        if (out_result) {
            *out_result = result;
        }
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// The desktop's dark/light preference as `Configuration.uiMode` night bits, set
/// from Rust before the init params are built. -1 means nobody said, which reports
/// `kUiModeNightNo`: guessing dark would be as wrong as guessing light.
static std::atomic<int> g_ui_mode_night{-1};

extern "C" void cordial_set_ui_mode_night(int night) {
    g_ui_mode_night.store(night, std::memory_order_relaxed);
}

/// Whether this host has a touchscreen, as the display backend found it.
///
/// -1 means nobody has said, which reports "no touchscreen" and which
/// `host_has_touchscreen` distinguishes out loud the first time anything asks.
/// That is the honest default rather than a convenient one: a run where the
/// window never opened has not established that a touchscreen exists, and
/// `isTouchDevice` is the one field of the three the engine actually reads.
static std::atomic<int> g_touchscreen_present{-1};

/// Set from Rust once the seat's devices are known, before the engine is
/// initialised.
///
/// **This is latched for the session in practice, and the reason is ordering
/// rather than policy.** `android::input::report_touchscreen` runs from the
/// display backend's `open()`, which `bin/load/` calls before
/// `cordial_appbridge_init`/`cordial_set_init_params`; the engine reads
/// `isTouchDevice` during that initialisation and there is no call anywhere in
/// this build by which a platform revises it afterwards. So a touchscreen
/// plugged in after startup gets its events routed — `android::input` decides
/// that per event — but arrives too late to change what the engine was told
/// about the device. Writing it later is harmless and simply has no reader.
extern "C" void cordial_set_touchscreen_present(int present) {
    g_touchscreen_present.store(present ? 1 : 0, std::memory_order_relaxed);
}

// `extern "C++"` because this whole region sits inside an `extern "C"` block,
// and a definition in there acquires C language linkage however deep in a
// namespace it is: `nm` on the object showed a bare `T ui_mode_night_bits`
// against a mangled `U cordial::...` at the call site. That is the second half
// of the same latent link failure the declarations near `Configuration`
// describe -- `ui_mode_night_bits` has had it since it was written and only
// escaped notice because its one caller was dead code that `--gc-sections`
// threw away. The linkage specification is the smallest honest fix; splitting
// the surrounding block would move a dozen unrelated entry points.
extern "C++" {
namespace cordial {
bool host_has_touchscreen() {
    int reported = g_touchscreen_present.load(std::memory_order_relaxed);
    // Once, and only from the first caller, because the two fields that ask are
    // built one after the other and two identical lines in a log read as a bug
    // in whatever is between them. -1 and 0 are worth distinguishing from a
    // log: "the backend looked and found no touchscreen" and "the backend never
    // got as far as looking" are different runs and both report false.
    static std::once_flag said;
    std::call_once(said, [reported] {
        cordial_logf(CORDIAL_LOG_INFO, "input", "host touchscreen: %s (%s)", reported > 0 ? "yes" : "no",
               reported < 0 ? "no display backend reported a seat"
                            : "reported by the display backend");
    });
    return reported > 0;
}

jint ui_mode_night_bits() {
    // `Configuration.UI_MODE_NIGHT_YES`/`_NO`. Spelled as literals because the
    // named constants are class-scoped members of the InitParams builder above
    // and are not reachable from here; they carry the same two values.
    return g_ui_mode_night.load(std::memory_order_relaxed) > 0 ? 0x20 : 0x10;
}
} // namespace cordial
} // extern "C++"

/// `AConfiguration`'s half of the host locale: two bytes each, not terminated,
/// and zero for "not set", which is also where a three-letter language goes.
/// `name` is a locale to parse instead of the host's, for the test.
extern "C" void cordial_host_locale(const char* name, char language[2], char country[2]) {
    const cordial::HostLocale l = name ? cordial::parse_locale(name) : cordial::host_locale();
    memset(language, 0, 2);
    memset(country, 0, 2);
    if (l.language.size() == 2) memcpy(language, l.language.data(), 2);
    if (l.country.size() == 2) memcpy(country, l.country.data(), 2);
}

extern "C" void cordial_set_display_size(int width, int height) {
    if (width > 0 && height > 0) {
        cordial::set_display_size(width, height);
    }
}

/// Physical pixels per density-independent pixel. Called before
/// `initializeNativeCode`, which is the only time the engine reads the
/// resulting `DisplayMetrics.density` (docs/analysis/log-platform.md).
extern "C" void cordial_set_display_scale(float scale) {
    cordial::set_display_scale(scale);
}

/// Zero or negative is accepted and means "unknown", unlike its neighbour
/// above which refuses it. The difference is deliberate: a display with no
/// pixels is a bug, a display with no *reported millimetres* is an ordinary
/// thing for a compositor to say.
extern "C" void cordial_set_display_physical_mm(int width_mm, int height_mm) {
    cordial::set_display_physical_mm(width_mm > 0 ? width_mm : 0,
                                     height_mm > 0 ? height_mm : 0);
}

/// `FlagJniInterface.nativeGetFInt(String, int)I` — read a live `FInt` back out
/// of the engine.
///
/// Read-only, and that is the point. This exists because Cordial had no way to
/// ask the engine what value a flag actually holds, only to push values in and
/// infer from behaviour. That inference went wrong: setting `FLogNativeDM` in
/// `flags.json` *silenced* the channel at every value tried, including 100,
/// while the same mechanism took `FLogAppShellReporter` from 0 to 14 lines. One
/// of those two readings has to be wrong about what the override does, and
/// guessing which cost a session. See docs/analysis/flag-init.md §22.
///
/// The second argument is the default the engine returns when the flag is not
/// registered, so passing a sentinel distinguishes "set to zero" from "not a
/// flag" — a distinction the log alone cannot make.
int cordial_get_fint(void* fn, const char* name, jint fallback, jint* out_result,
                     char* err, size_t err_len) {
    using Call = jint (*)(JNIEnv*, jclass, jstring, jint);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativeGetFInt is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/client/flags/FlagJniInterface");
        auto sname = cordial::S_pub(name ? name : "");
        jint result = reinterpret_cast<Call>(fn)(
            env->GetJNIEnv(),
            (jclass)cordial::to_jni(env, cls),
            (jstring)cordial::to_jni(env, sname),
            fallback);
        if (out_result) {
            *out_result = result;
        }
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// `NativeGLInterface.nativeInitClientSettingsCachedCompressed([B, String, String,
/// String, long, boolean)I`
///
/// Hands the engine back its own compressed flag cache (`flag_cache.dat`). Whether
/// this path sets the engine's flags-loaded state is **not established**
/// (docs/analysis/flag-init.md §22). The trailing `long` and `boolean` are passed
/// through as given, like the strings.
int cordial_init_client_settings_cached_compressed(void* fn, const void* data, size_t len,
                                                   const char* a, const char* b, const char* c,
                                                   long long when, int flag, jint* out_result,
                                                   char* err, size_t err_len) {
    using Call = jint (*)(JNIEnv*, jclass, jbyteArray, jstring, jstring, jstring, jlong, jboolean);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativeInitClientSettingsCachedCompressed is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        auto bytes = std::make_shared<jnivm::Array<jbyte>>(static_cast<jsize>(len));
        if (len != 0 && data != nullptr) {
            memcpy(bytes->getArray(), data, len);
        }
        auto sa = cordial::S_pub(a ? a : "");
        auto sb = cordial::S_pub(b ? b : "");
        auto sc = cordial::S_pub(c ? c : "");
        jint result = reinterpret_cast<Call>(fn)(
            env->GetJNIEnv(),
            (jclass)cordial::to_jni(env, cls),
            (jbyteArray)cordial::to_jni(env, bytes),
            (jstring)cordial::to_jni(env, sa),
            (jstring)cordial::to_jni(env, sb),
            (jstring)cordial::to_jni(env, sc),
            static_cast<jlong>(when),
            static_cast<jboolean>(flag ? JNI_TRUE : JNI_FALSE));
        if (out_result) {
            *out_result = result;
        }
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// `NativeGLInterface.nativePostClientSettingsLoadedInitialization3(List)V`
///
/// The finishing step of the client-settings handshake on the real app's
/// side. Called with an empty `ArrayList` — the honest starting point, since
/// nothing here knows what real elements the list would otherwise carry.
int cordial_post_client_settings_loaded(void* fn, char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jclass, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativePostClientSettingsLoadedInitialization3 is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        auto list = cordial::JavaList::ctor(env, nullptr);
        reinterpret_cast<Call>(fn)(
            env->GetJNIEnv(),
            (jclass)cordial::to_jni(env, cls),
            (jobject)cordial::to_jni(env, list));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

} // extern "C"

extern "C" {

/// `MainGameActivity.nativePreloadFlagOverrides(String)V`
///
/// Takes one `String` per the dex descriptor
/// (`com/roblox/client/startup/MainGameActivity.nativePreloadFlagOverrides
/// (Ljava/lang/String;)V`). This wrapper hands whatever JSON text it is given
/// straight through, unexamined, so the caller can experiment with candidate
/// shapes (a flat `{"FlagName":"value"}` map vs. the doubly-wrapped
/// `{"applicationSettings":{...}}` shape the real `ClientSettings` endpoint
/// returns) and compare the resulting JNI trace / flags verdict.
int cordial_preload_flag_overrides(void* fn, const char* json, char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject, jstring);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativePreloadFlagOverrides is not exported");
        return -1;
    }
    try {
        // An instance native (per `cordial_set_init_params`'s precedent just
        // above): the second argument is an Activity instance, not the class.
        auto activity = std::make_shared<jnivm::Object>();
        auto s = cordial::S_pub(json ? json : "");
        reinterpret_cast<Call>(fn)(
            env->GetJNIEnv(),
            (jobject)cordial::to_jni(env, activity),
            (jstring)cordial::to_jni(env, s));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

} // extern "C"

extern "C" {

/// `NativeGLInterface.nativeAppBridgeV2InitWithParams(InitParams)`
///
/// The real entry to Roblox's app bridge. The launcher Activity is
/// `ActivitySplash`, whose default target is `ActivityNativeMain` — not the AGDK
/// `MainGameActivity`, which the manifest marks `exported=false`. The chain that
/// actually brings the client up runs through here, not through
/// `MainGameActivity.nativeAppBridgeSetInitParams`.
int cordial_appbridge_init(void* fn, const char* assets, int width, int height, char* err,
                           size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or the app-bridge native is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        auto params = cordial::InitParams::Create(env, assets, width, height);
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(),
                                   (jobject)cordial::to_jni(env, cls),
                                   (jobject)cordial::to_jni(env, params));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// A static native taking one `android.app.Activity` on an arbitrary class:
/// `NativeGLInterface.initMaquettesSDK(Activity)`, which the Quest app runs on
/// its own executor thread right after `nativeAppBridgeV2StartAppWithParams`.
int cordial_call_static_activity(void* fn, const char* class_name, char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env || !class_name) {
        snprintf(err, err_len, "no JavaVM, or the native is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass(class_name);
        auto activity = cordial::AndroidActivity::Create(env);
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(), (jobject)cordial::to_jni(env, cls),
                                   (jobject)cordial::to_jni(env, activity));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// A no-argument native on an arbitrary class.
///
/// `nativeAppBridgeAppStart` lives on `NativeAppBridgeInterface`, not
/// `NativeGLInterface` — which is why searching the GL interface for it kept
/// coming up empty. The Waydroid capture shows the real client calling it first,
/// before `nativeAppBridgeV2Init`.
int cordial_appbridge_call_bare_cls(void* fn, const char* class_name, char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env || !class_name) {
        snprintf(err, err_len, "no JavaVM, or the native is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass(class_name);
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(), (jobject)cordial::to_jni(env, cls));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// A `NativeGLInterface` native taking no arguments — `nativeAppBridgeStartLuaAppDM`.
///
/// "Start Lua App DataModel": the Lua app shell is what Roblox actually renders
/// on this platform, so this is the call that turns a live engine into a drawing
/// one.
int cordial_appbridge_call_bare(void* fn, char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or the native is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(), (jobject)cordial::to_jni(env, cls));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

} // extern "C"

extern "C" {

/// `NativeGLInterface.nativeAppBridgeV2StartAppWithParams(StartAppParams)`
///
/// The call that hands the engine its window. Everything before it is setup.
int cordial_appbridge_start_app(void* fn, const char* assets, int width, int height, char* err,
                                size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or StartAppWithParams is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        // Reuses the android/view/Surface type registered in game_activity.cpp —
        // registering a second C++ class for the same Java name makes libjnivm throw.
        auto surface = cordial::AppSurface::Create(env);
        auto params = cordial::StartAppParams::Create(env, assets, width, height, surface);
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(),
                                   (jobject)cordial::to_jni(env, cls),
                                   (jobject)cordial::to_jni(env, params));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// `NativeGLInterface.nativeAppBridgeV2StartGameWithParam(StartGameParams)I`
///
/// The Game half's start: what Android's Java calls when the app shell
/// publishes `Game.launch`. `*out` receives the native's own int result.
int cordial_appbridge_start_game(void* fn, const char* assets, int width, int height,
                                 const cordial::StartGameFields* fields, int* out, char* err,
                                 size_t err_len) {
    using Call = jint (*)(JNIEnv*, jobject, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env || !fields) {
        snprintf(err, err_len, "no JavaVM, or StartGameWithParam is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        auto params = cordial::StartGameParams::Create(env, assets, width, height, *fields);
        *out = reinterpret_cast<Call>(fn)(env->GetJNIEnv(), (jobject)cordial::to_jni(env, cls),
                                          (jobject)cordial::to_jni(env, params));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// `NativeGLInterface.nativeAppBridgeV2LeaveGame()V`: the Game half's
/// leave. On Android `ExperienceSession` calls it (`ih/h0.t` in the Quest
/// build's dex); here only the development control surface does, since what
/// the engine publishes when the player leaves is not established.
int cordial_appbridge_leave_game(void* fn, char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or LeaveGame is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(), (jobject)cordial::to_jni(env, cls));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

/// `NativeGLInterface.nativeAppBridgeV2UpdateSurfaceAppWithPlatformParams(Surface,
/// PlatformParams)` and `...UpdateSurfaceGameWithPlatformParams(Surface,
/// PlatformParams, Activity)`.
///
/// Sober calls both during startup and again later, and not making them was a
/// large measured difference from it (docs/analysis/app-bridge.md §10). Whether
/// the server wants them before it stops sending disconnect reason 304 is **not
/// established**.
/// Signatures are from the dex method table (`tools/dex_method.py`).
static int update_surface(void* fn, const char* assets, int width, int height, bool with_activity,
                          char* err, size_t err_len) {
    using CallApp = void (*)(JNIEnv*, jobject, jobject, jobject);
    using CallGame = void (*)(JNIEnv*, jobject, jobject, jobject, jobject);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or the UpdateSurface native is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/engine/jni/NativeGLInterface");
        // The same Surface and PlatformParams `StartAppWithParams` builds — one
        // registered `android/view/Surface` C++ class for the one Java name, or
        // libjnivm throws on the second registration.
        auto surface = cordial::AppSurface::Create(env);
        auto params = cordial::PlatformParams::Create(env, assets, width, height);
        if (with_activity) {
            auto activity = cordial::AndroidActivity::Create(env);
            reinterpret_cast<CallGame>(fn)(env->GetJNIEnv(),
                                           (jobject)cordial::to_jni(env, cls),
                                           (jobject)cordial::to_jni(env, surface),
                                           (jobject)cordial::to_jni(env, params),
                                           (jobject)cordial::to_jni(env, activity));
        } else {
            reinterpret_cast<CallApp>(fn)(env->GetJNIEnv(),
                                          (jobject)cordial::to_jni(env, cls),
                                          (jobject)cordial::to_jni(env, surface),
                                          (jobject)cordial::to_jni(env, params));
        }
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

int cordial_appbridge_update_surface_app(void* fn, const char* assets, int width, int height,
                                         char* err, size_t err_len) {
    return update_surface(fn, assets, width, height, /*with_activity=*/false, err, err_len);
}

int cordial_appbridge_update_surface_game(void* fn, const char* assets, int width, int height,
                                          char* err, size_t err_len) {
    return update_surface(fn, assets, width, height, /*with_activity=*/true, err, err_len);
}

} // extern "C"

extern "C" {

/// One of `JNIActivityLifecycleCallbacks`' natives, all of which take the
/// Activity's name.
///
/// Android's `Application.ActivityLifecycleCallbacks` fires these as the Activity
/// moves through its states, and the engine stores per-Activity context —
/// including the JNI environment it later reaches through — when it does.
/// Nothing in Cordial was driving them, which is why the engine held a null
/// environment on the game thread and faulted calling FindClass through it.
int cordial_activity_lifecycle(void* fn, const char* activity, char* err, size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject, jstring);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or the lifecycle native is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass(
            "com/roblox/universalapp/activitylifecyclecallbacks/JNIActivityLifecycleCallbacks");
        auto name = cordial::S_pub(activity);
        reinterpret_cast<Call>(fn)(env->GetJNIEnv(),
                                   (jobject)cordial::to_jni(env, cls),
                                   (jstring)cordial::to_jni(env, name));
        return 0;
    } catch (const std::exception& e) {
        snprintf(err, err_len, "%s", e.what());
        return -1;
    } catch (...) {
        snprintf(err, err_len, "non-standard C++ exception");
        return -1;
    }
}

} // extern "C"
