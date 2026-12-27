// `MainGameActivity.nativeAppBridgeSetInitParams`: the engine's launch state.
//
// Roblox draws nothing until it has been told where the service lives, what the
// device is and what the viewport looks like. That is this object.
//
// Field names and types come from the shipping APK's dex; libjnivm binds field
// hooks by name and descriptor.
//
// The engine never reads `PlatformParams.isKeyboardDevice` or `isMouseDevice`
// (`isTouchDevice` and `dpiScale` are read). See
// docs/analysis/platform-identity.md.

#include <jnivm.h>

#include "insets.h"
#include "host_locale.h"
#include "cordial_log.h"
#include <vector>
#include <sys/statvfs.h>

#include <atomic>
#include <cctype>
#include <cstdint>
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
extern "C" void cordial_note_experience_stop(void);
extern "C" void cordial_note_home_ready(void);
extern "C" void cordial_note_flags_failed(void);

namespace cordial {
class Surface;

/// Convert a C++ object into a `jobject` the way libjnivm expects.
///
/// A raw `reinterpret_cast<jobject>(p.get())` looks right, since a `jobject` is
/// libjnivm's own `Object*`, but it skips setting `obj->clazz` (every lookup then
/// resolves against `FindClass("Invalid")`) and parking the `shared_ptr` in the
/// local frame, which keeps the object alive for the call. The failure is
/// silent: the engine reads nothing and takes its failure path.
template <class T>
static auto to_jni(jnivm::ENV* env, const std::shared_ptr<T>& p) {
    return jnivm::JNITypes<std::shared_ptr<T>>::ToJNIType(env, p);
}

using jnivm::Class;
using jnivm::ENV;
using jnivm::Object;
using jnivm::String;

jnivm::ENV* process_env();

/// Who is signed in, defined in `android_classes.cpp`.
///
/// **`StartAppParams` and `NativeUserJavaInterface` have to agree.** The engine
/// reads both, at different times, so both come from this one source.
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
/// resolved by `android::density_scale` on the Rust side. Do not parse
/// `CORDIAL_DPI_SCALE` again here: two parsers told the engine two densities.
static float g_scale = 1.0f;

/// Tell the framework layer how big the window actually is.
///
/// `DisplayMetrics`, the User-Agent's resolution and the `AConfiguration` screen
/// size are built from these, and claim 1280x720 until it is called. INFERRED:
/// that the engine scales pointer deltas by any of it.
void set_display_size(int width, int height) {
    g_width = width;
    g_height = height;
}

void set_display_scale(float scale) {
    if (scale > 0.0f && scale <= 8.0f) {
        g_scale = scale;
    }
}

/// The display's physical size in millimetres, or zero for unknown.
///
/// Zero is a real state: a compositor may report no physical size, and several
/// do for virtual or remote outputs. `DeviceUtils` then returns null, which the
/// engine handles, rather than a made-up number.
std::atomic<int> g_width_mm{0};
std::atomic<int> g_height_mm{0};

void set_display_physical_mm(int width_mm, int height_mm) {
    g_width_mm.store(width_mm, std::memory_order_relaxed);
    g_height_mm.store(height_mm, std::memory_order_relaxed);
}

class AndroidActivity;
/// Defined below with `Insets`; declared here so game_activity.cpp can
/// return one without duplicating the class.
std::shared_ptr<Insets> cordial_make_zero_insets(ENV* env);

/// Which device identity Cordial presents to the engine and to roblox.com.
///
/// `roblox-app` is the default: it claims to be the Roblox app and no form
/// factor. The default used to be `pc-windows-11`, which contradicted the Android
/// User-Agent a sign-in check's window has to send (ADR-063). `android-tablet`
/// alone asserts a mobile form factor (`InitParams.isTablet`), so it is the one
/// for mobile-tier defaults. `MetaQuest` is
/// the Quest build behind an OpenXR session, chosen by `cordial-run
/// --guest-arm64`; under the PC identity a game asking `VREnabled` got false.
///
/// This is an identity, not a graphics-quality request. roblox.com branches on
/// app against browser, not PC against Android
/// (docs/analysis/platform-identity.md).
///
/// The accepted spellings must match `DeviceProfile::parse` in
/// `crates/cordial-runtime/src/flags.rs`, **including what an unrecognised value
/// does** (fall back to `roblox-app` and say so), or the log reports one
/// identity while the engine is sent another.
enum class DeviceIdentity { RobloxApp, AndroidTablet, PcWindows11, MetaQuest };

static DeviceIdentity device_identity() {
    static const DeviceIdentity v = [] {
        const char* e = getenv("CORDIAL_DEVICE_PROFILE");
        if (!e) return DeviceIdentity::RobloxApp;
        std::string s(e);
        for (char& c : s) c = static_cast<char>(tolower(static_cast<unsigned char>(c)));
        while (!s.empty() && isspace(static_cast<unsigned char>(s.front()))) s.erase(s.begin());
        while (!s.empty() && isspace(static_cast<unsigned char>(s.back()))) s.pop_back();
        if (s.empty() || s == "roblox-app" || s == "app" || s == "roblox") {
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
        // Reported here and not only in `flags.rs`, because this is what
        // reaches the engine and a run of the client alone has to show it.
        cordial_logf(CORDIAL_LOG_WARN, "cordial",
                "CORDIAL_DEVICE_PROFILE=\"%s\" is not a device profile; using "
                "roblox-app. Known: roblox-app, android-tablet, pc-windows-11, meta-quest",
                e);
        return DeviceIdentity::RobloxApp;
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

/// The `getPlatformName()` answer that goes with the device identity, so
/// `android_classes.cpp` cannot disagree with the User-Agent and `BuildInfo`
/// model. mocktail's matching PC profile answers `Windows` too.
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

/// Brand, model and build fields for the profile, so that
/// `CORDIAL_DEVICE_PROFILE` cannot change InitParams and the User-Agent while
/// leaving WebRTC's `BuildInfo` (`unanswered_classes.cpp`) stale.
///
/// `sdk_version` stays `"33"` in every profile, because `DeviceParams.osVersion`
/// is load-bearing for Vulkan.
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
/// It has the shape of the real client's
/// (`docs/traces/waydroid-roblox-startup.log.gz`) with Cordial's own honest
/// values, and the device name stays `Cordial`: matching the format is not
/// claiming to be other hardware. INFERRED: that any of this matters to the
/// server.
///
/// [`device_identity`] chooses the shape. `AndroidTablet` is the trace's.
/// `PcWindows11` says `Windows`/`Desktop` (the others would contradict
/// `isTablet`), drops the API level and names `Cordial` as the store; the real
/// Windows client has not been captured, so no NT version is invented, and
/// roblox.com reads it as `data-app-type="uwp"`. `RobloxApp` sends only the
/// `RobloxApp/<v>(GlobalDist; ...)` token.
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

    // The engine build has four parts (2.730.0.790) and the User-Agent's app
    // version three, dropping the third. Derived so it cannot go stale when the
    // APK updates.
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
            // No space before the parenthesis, as in Sober's
            // `WebViewUserAgent`; the Android capture and the arms above have
            // one. Which roblox.com prefers is not established, so this copies
            // the one a working client sends. The device block is left out on
            // purpose.
            (void)ram_mb;
            snprintf(buf, sizeof buf, "RobloxApp/%s(GlobalDist; Cordial)", app.c_str());
            break;
    }
    return std::string(buf);
}

} // namespace cordial

/// Hands `build_user_agent`'s exact answer to the Rust side, so the web view and
/// `setWebviewUserAgent` present the same string as `InitParams.userAgent`.
///
/// Fills the caller's buffer and returns the full length whether or not it fit,
/// as `snprintf` does.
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
/// `density` is the scale factor against 160 dpi, so a desktop display is not a
/// phone's 2.5 to 3.0; reporting that would lay the client out for a screen held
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
        // Density and `g_width` have to move together: on HiDPI, density 2 lays
        // the same 1920 dp interface over 3840 pixels. Raising density alone
        // wrecks the layout.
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
/// Eighteen fields, all read by the engine, and an unanswered one is zero, a
/// specific wrong answer (`fontScale` 0.0 scales every glyph to nothing). The
/// numbers come from the same `g_width`/`g_height` and 160 dpi as
/// `DisplayMetrics`, which AConfiguration and PlatformParams must agree with.
// Both defined at the bottom of this file, and declared here because the fields
// that use them are built above that point.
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
    /// `TOUCHSCREEN_FINGER` or `NOTOUCH`; must agree with
    /// `PlatformParams.isTouchDevice`.
    ///
    /// The engine reads this once, inside `initializeNativeCode`. Whether the
    /// seat has reported its touchscreen by then is untested; `isTouchDevice`
    /// is the field measured to matter.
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
/// The engine reads both fields by id, so both have to be hooked: an unresolved
/// field is not one that reads zero.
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
/// The dex of 2.749.0.1427 declares the getter static, taking a `Context`. A
/// hook without that argument never matches and the engine logs that the call
/// returned null (#279).
///
/// **Null when the size is unknown, never a guess.** The engine handles that.
/// Virtual and remote outputs, and X11, get the null.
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
        // is named `Context` while this is hooked and put back after. A
        // `Context` class of our own would bind, then throw on the activity the
        // engine actually passes.
        env->GetClass<Object>("android/content/Context");
        c->Hook(env, "getScreenPhysicalSizeInMillimeters",
                &DeviceUtils::getScreenPhysicalSizeInMillimeters);
        env->GetClass<Object>("java/lang/Object");
    }
};

std::shared_ptr<Insets> cordial_make_zero_insets(ENV* env) { return Insets::Create(env); }

/// `androidx.core.view.WindowInsetsCompat$Type`
///
/// The bit values need not match AndroidX's: the only consumer of the mask is
/// Cordial's `getWindowInsets`, which answers zero for every family, so they
/// only have to be distinct. Take them from the capture if real insets are ever
/// returned.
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
/// Typed because `StartAppParams.surface` is declared `Landroid/view/Surface;`
/// and libjnivm matches on the descriptor of the C++ return type.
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

/// `java.util.ArrayList`, enough of it to hand the engine an empty `List` for
/// `nativePostClientSettingsLoadedInitialization3`.
///
/// It stands for Android's `getHistoricalProcessExitReasons()`, so empty is the
/// correct value: no prior abnormal exit. See docs/analysis/flag-init.md.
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

        // And again on the interface: libjnivm resolves against the exact class
        // it is given and does not walk to an interface as ART does, so
        // `java/util/List` `size` and `get` would stay stubs. Keep both.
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
/// The engine builds one over JNI (`new NativeFlagsInitResult(id)`, then
/// `addBoolean` per flag) and returns it from `nativeInitializeNativeFlags`.
/// Without it every flag load fails.
///
/// **`<init>` must be a static hook.** libjnivm rewrites every instance lookup
/// of `<init>` into a static one (`jnivm/internal/method.cpp`), so register it
/// with `Class::Hook` as an `(ENV*, Class*, jint)` factory. See
/// docs/analysis/flag-init.md.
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
        // All of these need registering: an implemented but unregistered method
        // is as silent a failure as a mismatched descriptor, and the engine gets
        // a stub for a flag it just cached.
        //
        //     getNativeFlagProviderId ()I
        //     getBooleanCachedMap     ()Ljava/util/Map;
        //     resolveFlagValue        (Ljava/lang/String;)Z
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
/// Just enough for `ClientLocalFlags.getAll()` to return an object instead of
/// null, which is not safe to hand back to the engine.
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
/// Returned by `NativeGLInterface.readLocalFlags()`, built by the engine with
/// `new ClientLocalFlags()` and `add(name, value)`. `<init>` is a static factory
/// for the same libjnivm reason as `NativeFlagsInitResult`.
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
            // JavaMap stores `jboolean` and these values are strings, so only
            // presence survives. Nothing reads `getAll()`'s contents; this only
            // makes the call safe.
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

/// `com.roblox.client.startup.NativeHelper`: the engine's status channel back
/// into the app.
///
/// `onFlagsFailed` fires on every launch and **does not mean the flags failed to
/// load**, nor does it gate rendering. See docs/analysis/flag-init.md and
/// render-gate.md.
///
/// On some machines the state it reports leads to a first-launch crash (`Can't
/// initialize the TaskScheduler before flags have been loaded`, #21), a race
/// between the engine's "Main" thread and Cordial's app bridge start calls. Why
/// some hosts lose it is INFERRED (flag-init.md §50 and §51).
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
    /// The buffer is the flag cache for the app to keep (Android's
    /// `flag_cache.dat`).
    ///
    /// The parameter type is the point: the engine looks this up as
    /// `(Ljava/nio/ByteBuffer;)V`, and `shared_ptr<Object>` derives
    /// `(Ljava/lang/Object;)V`, a hook that registers and is never called.
    /// `tools/hook_descriptors.py` finds these.
    static void onFlagsLoaded(ENV*, Object*, std::shared_ptr<jnivm::ByteBuffer> buf) {
        cordial_logf(CORDIAL_LOG_DEBUG, "roblox", "flags loaded (%lld bytes)",
                buf ? static_cast<long long>(buf->capacity) : -1LL);
    }
    static void onAppReady(ENV*, Object*, std::shared_ptr<String> s) {
        cordial_logf(CORDIAL_LOG_INFO, "roblox", "app ready: %s", s ? s->c_str() : "");
        if (s && std::string(s->c_str()) == "Home") cordial_note_home_ready();
    }

    // The experience lifecycle, `void` notifications the app listens for.
    // Unanswered, each is an unresolved symbol. Whether answering them bears on
    // the 304 disconnect is not established.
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
    /// A session identifier, not a credential, but next to the boundary that
    /// carries `.ROBLOSECURITY`, so it is counted and not printed: logs get
    /// pasted into issues.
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
    /// libjnivm hands the engine a placeholder for an unhooked name, and if one
    /// throws it logs `FATAL: Java exception occurred in JNI call`.
    /// `onEngineInitialized` shares a call template with `onFlagsFailed`
    /// (flag-init.md §3); whether answering it changes that verdict is not
    /// established.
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
    static void onExperienceStop(ENV*, Object*, jdouble milliseconds) {
        cordial_logf(CORDIAL_LOG_INFO, "roblox", "experience stop (%.3f s)",
                static_cast<double>(milliseconds) / 1000.0);
        cordial_note_experience_stop();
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
/// The engine asks `getAllocatableBytes` before building its content store;
/// unresolved, it reads zero. INFERRED that storage is gated on it. `statvfs` on
/// the working directory (the profile's), the filesystem the store would live
/// on.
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
        // Instance, per the dex's ACC_STATIC bit. A JNI trace line saying
        // `Class=java/lang/Class` names the receiver's class and does not show
        // the call is static.
        c->HookInstanceFunction(env, "getAllocatableBytes",
                                &LocalStorageManager::getAllocatableBytes);
    }
};

/// `android.content.res.Resources`
///
/// Android reaches the screen through
/// `activity.getResources().getDisplayMetrics()`, so hooking the Activity alone
/// leaves `getResources` null.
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

/// `android.app.Activity`
///
/// The only Activity the engine gets on the app-bridge path. Left null, it asks
/// the null for its display metrics and stops.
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
/// field the engine reads, to tell "read and ignored" from "never read"
/// (docs/analysis/platform-identity.md §2e). `DeviceParams.deviceName` is the
/// control, known to arrive. The getters are registered only when on, so the
/// probe cannot change an ordinary client.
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
        // The API *level*, which the engine gates on: at 15 it refused Vulkan
        // ("Android version is too old"), and only this field moves that, not
        // `ro.build.version.sdk` or `android_get_device_api_level()`.
        //
        // "33" whatever the device identity: it is a compatibility gate, and no
        // value has been captured for a PC client.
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
            // The control: `deviceName` comes back out in `[FLog::Graphics]
            // Vulkan Android Device: Cordial`, so if this getter does not fire
            // the probe is broken.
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
        // Only `isTouchDevice` is read (twice per cold start, measured).
        // `isKeyboardDevice` and `isMouseDevice` are **never read**, so they
        // cannot be the cause when input misbehaves.
        p->isKeyboardDevice = true;
        p->isMouseDevice = true;
        // The headset is the input device under the Quest identity: its
        // controllers, through OpenXR. Never read either way (above), so this
        // keeps the identity's fields agreeing rather than changing input.
        if (device_identity() == DeviceIdentity::MetaQuest) {
            p->isKeyboardDevice = false;
            p->isMouseDevice = false;
        }
        // What the display backend found on the seat, or
        // `CORDIAL_INPUT_TOUCH`; see `android::input::report_touchscreen`.
        p->isTouchDevice = cordial::host_has_touchscreen() ? JNI_TRUE : JNI_FALSE;
        // Roblox lays out in dp and picks image-asset resolutions from this; at
        // 1.0 on HiDPI the app shell looks coarse. It has to move with the
        // surface size.
        p->dpiScale = g_scale;
        // Physical size at about 96 DPI, a desktop display; a phone's 400+ would
        // scale the UI for arm's length. `width`/`height` are physical pixels,
        // so the divisor includes the output scale.
        p->viewportWidthMm = static_cast<jint>(width * 25.4 / (96.0 * g_scale));
        p->viewportHeightMm = static_cast<jint>(height * 25.4 / (96.0 * g_scale));
        to_jni(env, p);
        return p;
    }

    static void Register(ENV* env) {
        env->GetClass<PlatformParams>("com/roblox/engine/jni/model/PlatformParams");
        auto c = env->GetClass("com/roblox/engine/jni/model/PlatformParams");
        if (trace_param_reads()) {
            // The same values through getters, so the reads are observable.
            // `dpiScale` is a second control, known to reach the engine.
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
        // With the trailing slash: the Android engine settles on
        // `https://www.roblox.com/` (docs/traces/waydroid-roblox-startup.log.gz),
        // and handed the bare form this one logged it without (#2).
        p->baseURL = S(kBaseUrl);
        p->buildVariant = S("release");
        // See `build_user_agent`. Printed unconditionally because the
        // User-Agent goes out on the wire and appears in no other log, and with
        // the platform name (answered in `android_classes.cpp`,
        // `CORDIAL_PLATFORM_NAME` included) so a run shows the two agree.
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
        // **The one field here that asserts a mobile form factor**, true only
        // under `android-tablet` (tablet agrees with the XLARGE reported through
        // AConfiguration). **`roblox-app` is not a request for mobile-tier
        // graphics.**
        p->isTablet = device_identity() == DeviceIdentity::AndroidTablet;
        // True for the Quest build, which only runs behind an OpenXR session
        // (`cordial-run --guest-arm64` sets CORDIAL_VR_DEVICE). It picks the app
        // shell's place: false loads `places/Mobile.rbxl`, whose white sky left
        // the VR menu floating in a void, true loads `places/Maquettes.rbxl`.
        // `CORDIAL_VR_DEVICE=0` is the control.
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
/// What delivers the surface: its `surface` field is the window the engine
/// renders into. AGDK's `onSurfaceCreatedNative` lifecycle cannot produce a
/// frame here (docs/analysis/render-gate.md).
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
        // The account `DID_LOG_IN` named, or the signed-out values. The engine
        // asks only once, inside `nativeAppBridgeV2StartAppWithParams`, so the
        // identity has to be restored before that call
        // (`crates/cordial-runtime/src/identity.rs`). Signed-out values with a
        // good cookie land on Landing (docs/design/sign-in.md §9).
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

/// What `cordial_appbridge_start_game` is handed: one `Game.launch` payload,
/// parsed in `crates/cordial-runtime/src/game_launch.rs`. Strings are never
/// null; a key the payload lacked arrives as "".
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
/// The Game half's counterpart of `StartAppParams`, which Android builds from
/// the `Game.launch` payload (docs/vr/play-button.md). The fields are the dex's
/// accessor list. Every getter logs its name when the engine calls it, the
/// evidence for which defaults matter.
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

/// Hook `getResources` onto the Activity classes registered elsewhere.
///
/// Typed here rather than in game_activity.cpp because libjnivm binds by the
/// descriptor of the C++ signature: a `shared_ptr<Object>` return never matches
/// `()Landroid/content/res/Resources;` and the hook is silently never called.
static std::shared_ptr<Resources> activity_get_resources(ENV* env, Object*) {
    return Resources::Create(env);
}

/// `activity.getNativeHelper().gameActivity_onFlagsFailed()` is the engine's
/// status channel. With a null helper the failure report itself crashes.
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

/// Test seam: the engine's experience-stop callback, as jnivm would call it.
extern "C" void cordial_test_experience_stop(double milliseconds) {
    cordial::NativeHelper::onExperienceStop(nullptr, nullptr, milliseconds);
}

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

/// `JNIAAssetManagerSetup.initNative(AssetManager)`, a *static* native.
///
/// How the engine gets its asset manager. Without it no content loads, so no app
/// shell, socket or frame.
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
/// `NativeSettingsInterface` tells the engine which directories it owns this way
/// (`nativeSetFilesDirectory`, `nativeSetCacheDirectory` and so on). Unset, it
/// resolves those paths against the working directory. Signatures are from the
/// dex.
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
/// Used for `NativeGLInterface.setTaskSchedulerBackgroundMode`, which the real
/// client calls just before starting the app bridge, since a scheduler left in
/// background mode does not render:
///
/// ```text
/// [FLog::AndroidGLView] rbx.datamodel: setTaskSchedulerBackgroundMode() enable:false context:ASMA.start
/// [FLog::JNIAppBridge] nativeAppBridgeV2StartApp:
/// ```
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

/// `NativeSettingsInterface.nativeSetDeviceInfo(DeviceParams)`, the dedicated
/// path for telling the engine what it runs on, besides the copy nested in
/// `InitParams`.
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

/// `LocalStorageManager.initStorageManagerNativeV3(AssetManager, String,
/// String)` initialises the content store (`RbxStorage`). The prototype is from
/// `tools/dex_method.py`; guessing arity has crashed the client.
///
/// The `AssetManager` is the empty object from `game_activity.cpp`: the native
/// side goes through `AAssetManager_fromJava`, so it only has to be the right
/// class.
///
/// **What the two strings are is not established.** They get the files and cache
/// directories, as `nativeSetBaseDataDirectories` does.
int cordial_init_storage_manager(void* fn, const char* a, const char* b, char* err,
                                 size_t err_len) {
    using Call = void (*)(JNIEnv*, jobject, jobject, jstring, jstring);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or initStorageManagerNativeV3 is not exported");
        return -1;
    }
    try {
        // **An instance, not the class.** The method is not ACC_STATIC, so the
        // second argument is `this`. Passing the `Class` object succeeds and
        // hands the engine the wrong kind of receiver. mocktail passes a
        // `NewObject` of `LocalStorageManager` here.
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

/// A static, zero-argument native returning `boolean`, added to read
/// `NativeSettingsInterface.nativeIsLuaLoginEnabled()` for diagnosis
/// (docs/design/sign-in.md). The receiver is the `Class` object, per JNI.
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
/// What Android's `bootstrapTheApp()` exists to reach. The engine reports back
/// through `NativeHelper.gameActivity_onFlagsLoaded` or `onFlagsFailed`.
int cordial_init_flags(void* fn, const char* settings_json, char* err, size_t err_len) {
    using Call = jobject (*)(JNIEnv*, jclass, jobjectArray);
    auto* env = cordial::process_env();
    if (!fn || !env) {
        snprintf(err, err_len, "no JavaVM, or nativeInitializeNativeFlags is not exported");
        return -1;
    }
    try {
        auto cls = env->GetClass("com/roblox/client/flags/FlagJniInterface");

        // The array is a list of flag *names to cache*, not a settings document:
        // given ClientSettings JSON, the engine takes the whole document as one
        // name. Values come from the engine's own load. The real client passes
        // the names in `docs/traces/native-flag-names.txt`.
        //
        // `settings_json` is a newline-separated list; blank lines are skipped.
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
/// `nativePassSupportedRefreshRates([F)V`. Whether telling the engine changes
/// anything is untested. Which rate to report across two outputs is decided in
/// `crates/cordial-runtime/src/refresh.rs`.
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

/// `NativeGLInterface.readLocalFlags()`: the engine returns its bundled or
/// cached flag defaults as a `ClientLocalFlags`. It takes no arguments, so
/// calling it directly forges nothing.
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
/// On Android the app fetches `clientsettings.roblox.com` and hands the response
/// to the engine through this, so passing Roblox's real response is the
/// legitimate interface. The roles of the three strings are not established;
/// they are passed through as given.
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

/// Whether this host has a touchscreen, as the display backend found it. -1 is
/// "nobody has said", which reports no touchscreen and is logged as such: a run
/// whose window never opened has not established one. `isTouchDevice` is the one
/// field of the three the engine reads.
static std::atomic<int> g_touchscreen_present{-1};

/// Set from Rust once the seat's devices are known, before the engine is
/// initialised.
///
/// **Latched for the session.** The engine reads `isTouchDevice` during
/// initialisation and nothing revises it later, so a touchscreen plugged in
/// after startup gets its events routed but does not change what the engine was
/// told.
extern "C" void cordial_set_touchscreen_present(int present) {
    g_touchscreen_present.store(present ? 1 : 0, std::memory_order_relaxed);
}

// `extern "C++"` because this region sits inside an `extern "C"` block, where a
// definition gets C linkage however deep in a namespace, and the call sites'
// mangled `cordial::...` symbols are then undefined.
extern "C++" {
namespace cordial {
bool host_has_touchscreen() {
    int reported = g_touchscreen_present.load(std::memory_order_relaxed);
    // Once, since two fields ask in a row. The log keeps -1 apart from 0, "never
    // looked" from "found none", though both report false.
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

/// Zero or negative means "unknown", unlike its neighbour which refuses it: a
/// display with no reported millimetres is ordinary.
extern "C" void cordial_set_display_physical_mm(int width_mm, int height_mm) {
    cordial::set_display_physical_mm(width_mm > 0 ? width_mm : 0,
                                     height_mm > 0 ? height_mm : 0);
}

/// `FlagJniInterface.nativeGetFInt(String, int)I`: read a live `FInt` back out
/// of the engine, read-only, so an override need not be inferred from behaviour
/// (docs/analysis/flag-init.md §22). The second argument is returned when the
/// flag is not registered, so a sentinel tells "set to zero" from "not a flag".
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

/// `NativeGLInterface.nativeInitClientSettingsCachedCompressed([B, String,
/// String, String, long, boolean)I`
///
/// Hands the engine back its own compressed flag cache (`flag_cache.dat`).
/// **Not established** that this sets its flags-loaded state
/// (docs/analysis/flag-init.md §22). Arguments are passed through as given.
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
    if (len > INT32_MAX) {
        snprintf(err, err_len, "the cached settings are longer than a Java array can be");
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

/// `NativeGLInterface.nativePostClientSettingsLoadedInitialization3(List)V`, the
/// finishing step of the client-settings handshake. Called with an empty
/// `ArrayList`.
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
/// The JSON is passed through unexamined, so the caller can try candidate shapes
/// (a flat map, or `{"applicationSettings":{...}}` as `ClientSettings` returns)
/// and compare the flags verdict.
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
/// The real entry to the app bridge. The launcher's chain runs `ActivitySplash`
/// to `ActivityNativeMain`, not the AGDK `MainGameActivity` (`exported=false`)
/// and its `nativeAppBridgeSetInitParams`.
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

/// A `NativeGLInterface` native taking no arguments, such as
/// `nativeAppBridgeStartLuaAppDM`. The Lua app shell is what Roblox renders, so
/// that call turns a live engine into a drawing one.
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

/// `NativeGLInterface.nativeAppBridgeV2LeaveGame()V`. On Android
/// `ExperienceSession` calls it; here only the development control surface does,
/// since what the engine publishes when the player leaves is not established.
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

/// `NativeGLInterface.nativeAppBridgeV2UpdateSurfaceAppWithPlatformParams` and
/// `...UpdateSurfaceGameWithPlatformParams(Surface, PlatformParams, Activity)`.
///
/// Sober calls both during startup and again later
/// (docs/analysis/app-bridge.md §10). Whether the server wants them before it
/// stops sending disconnect reason 304 is **not established**. Signatures are
/// from the dex (`tools/dex_method.py`).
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

/// One of `JNIActivityLifecycleCallbacks`' natives, which take the Activity's
/// name. The engine stores per-Activity context, including the JNI environment,
/// when these fire; undriven, it held a null environment on the game thread and
/// faulted in FindClass.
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
